"""Prepare committed work in an existing worktree for the lifecycle's adopt method.

The issue behavior is named after its Agenda item, so the item must exist before
Swamp runs. Every check here runs before that item is created; the behavior
verifies the worktree again when it records the adoption.
"""

import hashlib
import json
from pathlib import Path
import sys

from . import git_ops


FIELDS = {"request", "plan", "focusedChecks", "agent", "title", "note"}


def parse_record(inputs, *, item=None):
    """Validate the controller's record; the behavior validates the plan itself."""
    unknown = inputs.keys() - FIELDS
    if unknown:
        raise ValueError(f"adopt: unknown fields: {', '.join(sorted(unknown))}")
    request = inputs.get("request")
    if not isinstance(request, str) or not request.strip():
        raise ValueError("adopt needs --request with the user's words: they authorize skipping "
                         "planning, plan review and implementation, and running the recorded checks")
    plan = inputs.get("plan")
    if not isinstance(plan, dict) or any(
            not isinstance(plan.get(key), list) or not plan[key] for key in ("steps", "checks")):
        raise ValueError("adopt needs a plan object describing the delivered work, with nonempty steps and checks")
    if "focusedChecks" in inputs and inputs["focusedChecks"] is not True:
        raise ValueError("adopt.focusedChecks must be true when present")
    for key in ("title", "note"):
        value = inputs.get(key)
        if item is not None:
            if key in inputs:
                raise ValueError(f"adopt --item keeps the Agenda item's own requirements; omit {key}")
        elif not isinstance(value, str) or not value.strip():
            raise ValueError(f"adopt needs a nonempty {key} for the new Agenda issue, or --item for an existing one")
    return inputs


def inspect_work(control, worktree):
    """The committed work to adopt. Refuses anything the lifecycle could not review."""
    _, control_common = git_ops.canonical_repo(control)
    worktree, common = git_ops.canonical_repo(worktree)
    if common != control_common:
        raise ValueError("The worktree belongs to another Git repository")
    state = git_ops.inspect({"repoPath": str(control), "worktree": str(worktree)})
    if not state["branch"]:
        raise ValueError(f"{worktree} has a detached HEAD; check out a feature branch before adopting it")
    git_ops.branch_name(worktree, state["branch"])
    git_ops.clean(worktree)
    if git_ops.git(worktree, "rev-list", "--count", "refs/heads/main..HEAD")[1] == "0":
        raise ValueError(f"Branch {state['branch']} has no commits ahead of local main; there is nothing to adopt")
    return {"commonDir": common, "worktree": str(worktree), "branch": state["branch"], "commit": state["head"]}


def require_unowned(work, issue_key=None):
    """Refuse another issue's claim. Its pending start claims are reclaimed by start."""
    for owner in git_ops.read_owners(work["commonDir"] / "yinz-lifecycle"):
        if (not owner.get("pending") and owner["issueKey"] != issue_key
                and (owner["worktree"] == work["worktree"] or owner.get("branch") == work["branch"])):
            raise ValueError(f"Worktree or branch already belongs to issue {owner['issueKey']} "
                             f"at {owner['worktree']}; run drive for that issue instead")


def marker(work):
    identity = json.dumps([str(work["commonDir"]), work["branch"]])
    return f"yinz-adoption-{hashlib.sha256(identity.encode()).hexdigest()[:24]}"


def agenda(workspace, *args):
    return json.loads(git_ops.command(["agenda", "--workspace", workspace, "--json", *args], Path.cwd())[1])


def unfinished_item(workspace, work, run=agenda):
    """The item an interrupted adoption of this branch already created, if any."""
    found = [item["id"] for item in run(workspace, "item", "list", "--kind", "task", "--search", marker(work))["items"]
             if marker(work) in item["note"] and item["discarded_at"] is None
             and not item["completed"] and item["status"] != "cancelled"]
    return max(found, default=None)


def create_item(workspace, work, record, run=agenda):
    note = "\n\n".join((record["note"].strip(), f"Adopted branch: {work['branch']}\nMarker: {marker(work)}"))
    # A note often opens with a Markdown bullet; neither value may parse as an option.
    item = run(workspace, "item", "add", f"--note={note}", "--", record["title"].strip())["item"]
    if marker(work) not in item["note"]:
        raise ValueError("Agenda did not confirm the adopted issue")
    return item["id"]


def select_item(workspace, work, record, item=None, before_create=lambda: None):
    """The Agenda item for this work: the user's, a retry's, or a new one.

    `before_create` can still refuse the work while no item exists.
    """
    reused = None
    if item is None:
        item = reused = unfinished_item(workspace, work)
    require_unowned(work, f"{workspace}/{item}" if item else None)
    if item is None:
        before_create()
        item = create_item(workspace, work, record)
        print(f"issue-lifecycle: created Agenda issue {item}; if a later step fails, correct it and "
              "rerun the same adopt command", file=sys.stderr)
    elif reused:
        print(f"issue-lifecycle: continuing with Agenda issue {item} from an earlier adopt of this branch; "
              "its saved title and note are unchanged", file=sys.stderr)
    return item


def payload(work, record):
    """The adopt method's inputs, bound to the inspected commit."""
    return {
        "request": record["request"], "plan": record["plan"], "focusedChecks": record.get("focusedChecks", False),
        **{key: work[key] for key in ("worktree", "branch", "commit")},
    }
