"""Deliver a human handoff on the owning control turn's confirmed yield."""
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tempfile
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
ERRORS = (LifecycleError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError)


def read_json(command, *, env=None, check=True, timeout=5):
    result = subprocess.run(command, check=check, stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, timeout=timeout, env=env)
    return json.loads(result.stdout)


def stable_target(snapshot):
    # A user can type or answer a permission prompt without starting a new
    # turn. Only the stable owner, pane, conversation and turn identify it.
    return {field: snapshot[field] for field in
            ("server_instance", "pane_id", "provider", "conversation", "turn")}


def fence(identity):
    snapshot = read_json(["yinz", "--session", identity["session"], "agent", "closeout-snapshot",
                          identity["paneId"], "--json"])
    return stable_target(snapshot["closeout_target"])


@contextmanager
def watch(identity, cursor):
    command = ["yinz", "--session", identity["session"], "agent", "watch", "--pane", identity["paneId"],
               "--json", "--cursor", cursor]
    with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE) as stream:
        try:
            yield stream.stdout
        finally:
            stream.kill()


def capture(reference):
    """Resolve the full ref and return the Screen-verified owner and optional turn."""
    if not reference:
        return None, None
    try:
        reply = read_json(["yinz", "agent", "capture-controller", "--pane-ref", reference, "--json"], check=False)
        outcome = reply["outcome"]
        if outcome not in ("ok", "status_unavailable") or reply.get("ownership_verified") is not True:
            raise ValueError(f"control turn unavailable: {outcome}")
        session, pane = reply["controller_location"]
        if not isinstance(session, str) or not session.strip() or not re.fullmatch(r"terminal_[0-9]+", pane):
            raise ValueError("invalid controller location")
        identity = {"session": session, "paneId": pane}
        if outcome == "ok":
            target = stable_target(reply["closeout_target"])
            if target["pane_id"] != pane or not all(target.values()):
                raise ValueError("invalid controller capture target")
            cursor = reply.get("watch_cursor")
            if isinstance(cursor, str) and cursor:
                return identity, (target, cursor)
        print("issue-lifecycle: control turn unavailable", file=sys.stderr)
        return identity, None
    except ERRORS as error:
        print(f"issue-lifecycle: cannot resolve control pane ref: {error}", file=sys.stderr)
        return None, None


def arm(control, name, identity, reference, observation, handoff, issue_key):
    if not observation or handoff.get("decision") not in LABELS:
        return
    target, cursor = observation
    # The observer owns the subscription after the launcher exits. Release the
    # controlling turn only once the subscription has crossed its snapshot boundary.
    args = [sys.executable, "-m", "issue_lifecycle.attention", str(control), name,
            json.dumps(identity), json.dumps(target), handoff["id"], cursor, issue_key, reference]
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
    if kind == "observation_uncertain" and event.get("reason") == "payload_limit":
        return "uncertain" if event.get("pane_id") == target["pane_id"] else None
    if (event.get("pane_id"), event.get("conversation_id"), event.get("kind")) != (
            target["pane_id"], target["conversation"], target["provider"]):
        return None
    turn = event.get("provider_prompt_id" if target["provider"] == "claude" else "turn_id")
    if kind == "submission_acknowledged" and turn != target["turn"]:
        return "check_fence" if target["provider"] == "claude" else "expire"
    if turn != target["turn"]:
        return None
    if kind == "controller_question" and isinstance(event.get("question_token"), str) and event["question_token"]:
        return "question"
    if kind == "turn_completed":
        return "completed"
    if kind == "observation_uncertain":
        return "uncertain"
    if kind in {"turn_failed", "turn_interrupted"}:
        return "expire"
    return None


def current_handoff(root, name, identity, handoff_id, reference=None):
    expression = f'modelName == {json.dumps(name)} && (name == "state" || name == "driver" || name == "handoff")'
    records = read_json(["swamp", "data", "query", expression, "--select", "content", "--json",
                         "--repo-dir", str(root), "--no-telemetry"])["results"]
    handoff = next((r for r in records if r.get("id") == handoff_id and r.get("status") == "current"), {})
    state = next((r for r in records if "issue" in r and "phase" in r), None)
    driver = next((r for r in records if "control" in r or "agent" in r), {})
    owner = driver.get("control", (driver.get("agent") or {}).get("control"))
    same_owner = owner and (owner["paneRef"] == reference if owner.get("paneRef") else owner == identity)
    if same_owner and state and handoff.get("decision") in LABELS:
        matches = (handoff["stateDigest"] == state_digest(state) if "stateDigest" in handoff
                   else handoff.get("state") == state)
        if matches:
            return handoff
    return None


def write_receipt(receipt, value):
    temporary = tempfile.NamedTemporaryFile(dir=receipt.parent, mode="w", delete=False)
    path = Path(temporary.name)
    try:
        with temporary:
            temporary.write(value)
        os.replace(path, receipt)
    finally:
        path.unlink(missing_ok=True)


class NotifierStartError(OSError):
    pass


def notify(command, *, timeout):
    try:
        process = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                   stderr=subprocess.PIPE, text=True)
    except OSError as error:
        raise NotifierStartError(str(error)) from error
    with process:
        try:
            stdout, stderr = process.communicate(timeout=timeout)
        except BaseException:
            process.kill()
            raise
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def delivered_keys(previous, handoff_id):
    if not previous:
        return []
    saved = json.loads(previous)
    if isinstance(saved, list):
        # Previous launchers saved the five-part key directly.
        return [saved] if saved[-1] == handoff_id else []
    return saved["keys"] if saved["handoff_id"] == handoff_id else []


def deliver(root, name, identity, target, handoff_id, question_token, lock_directory, issue_key, reference):
    key = [reference, target["server_instance"], target["conversation"], target["turn"], handoff_id]
    receipt = root / ".swamp" / "lifecycle-attention" / name
    with (issue_lock(lock_directory, issue_key),
          receipt.with_name(name + ".lock").open("a") as lock):
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            previous = receipt.read_text()
        except FileNotFoundError:
            previous = ""
        keys = delivered_keys(previous, handoff_id)
        if key in keys:
            return "done"
        handoff = current_handoff(root, name, identity, handoff_id, reference)
        if not handoff or fence(identity) != target:
            return "done"
        issue = (handoff.get("lifecycle") or handoff["state"])["issue"]
        reason = " ".join(handoff["reason"].split())
        if len(reason) > 240:
            reason = reason[:239] + "…"
        message = f'{issue["workspace"]}/{issue["itemId"]}: {LABELS[handoff["decision"]]}. {reason}'
        expires_at_ms = time.time_ns() // 1_000_000 + 5000

        def remaining():
            return (expires_at_ms * 1_000_000 - time.time_ns()) / 1_000_000_000

        for attempt in range(2):
            if question_token:
                guard = ["--question-token", question_token]
            else:
                timeout = remaining()
                if timeout <= 0:
                    return "done"
                status = read_json(["yinz", "--session", identity["session"], "agent", "status", identity["paneId"],
                                    "--conversation", target["conversation"], "--json"], timeout=timeout)
                row = next((r for r in status["agents"] if r["pane_id"] == target["pane_id"]), {})
                if (row.get("agent", {}).get("state") != "Idle" or row.get("background")
                        or row.get("background_tasks") or row.get("input_revision") is None):
                    return "wait_for_state"
                guard = ["--input-revision", str(row["input_revision"])]
            # A lost reply can follow a successful enqueue. Roll back the claim only
            # while the command is unsent or when its reply confirms non-delivery.
            write_receipt(receipt, json.dumps({"handoff_id": handoff_id, "keys": [*keys, key]}))
            timeout = remaining()
            if timeout <= 0:
                write_receipt(receipt, previous)
                return "done"
            try:
                result = notify(["yinz", "agent", "notify-if-yielded", "--pane-ref", reference,
                                 "--fence", json.dumps(target), *guard, "--expires-at-unix-ms", str(expires_at_ms),
                                 "--json", "--", message], timeout=timeout)
                reply = json.loads(result.stdout)
                outcome = reply.get("outcome")
                if outcome == "ok":
                    return "done"
                if outcome not in {"target_changed", "rejected", "status_unavailable", "expired", "input_revision_mismatch"}:
                    raise LifecycleError(reply.get("message") or "guarded notification delivery was not confirmed")
            except NotifierStartError:
                write_receipt(receipt, previous)
                raise
            except BaseException:
                # Screen can still enqueue until its deadline even if the client exited.
                while (delay := remaining()) > 0:
                    time.sleep(delay)
                raise
            write_receipt(receipt, previous)
            if reply.get("server_instance") != target["server_instance"]:
                return "done"
            if outcome == "input_revision_mismatch" and not question_token:
                if attempt == 0:
                    continue
                return "wait_for_state"
            if outcome == "rejected":
                return "stale_question" if question_token else "wait_for_state"
            return "done"


def observe(root, name, identity, target, handoff_id, cursor, issue_key, reference):
    _, common = canonical_repo(root)
    ready = False
    pending = None
    question_token = None
    with watch(identity, cursor) as stream:
        for line in stream:
            event = json.loads(line)["payload"]
            kind = event["event_type"]
            action = event_action(event, target)
            if pending != "expire":
                if action == "check_fence":
                    if fence(identity) != target:
                        pending = "expire"
                elif action and not (pending == "wait_for_state" and action == "completed"):
                    pending = action
                    question_token = event.get("question_token") if action == "question" else None
            if kind == "ready":
                # A lifecycle decision can already hold the issue lock during replay.
                print("ready", flush=True)
                ready = True
            if not ready:
                continue
            if pending == "expire":
                return
            if pending in {None, "uncertain"}:
                pane_uncertain = kind == "observation_uncertain" and event.get("pane_id") == target["pane_id"]
                if (pane_uncertain or kind in {"ready", "state_changed", "background_changed"}) and fence(identity) != target:
                    return
                continue
            # Uncertainty supersedes all previous yield evidence. Only a new
            # correlated completion or question can arm another delivery attempt.
            if pending == "wait_for_state" and kind not in {"state_changed", "background_changed"}:
                continue
            if action or kind in {"ready", "state_changed", "background_changed"}:
                result = deliver(root, name, identity, target, handoff_id, question_token,
                                 common / "yinz-lifecycle", issue_key, reference)
                if result == "done":
                    return
                pending = None if result == "stale_question" else result


if __name__ == "__main__":
    try:
        observe(Path(sys.argv[1]), sys.argv[2], json.loads(sys.argv[3]), json.loads(sys.argv[4]), *sys.argv[5:])
    except ERRORS as error:
        print(f"issue-lifecycle: attention delivery unavailable: {error}", file=sys.stderr)
