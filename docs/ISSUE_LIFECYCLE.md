# Local issue lifecycle

Use the [operator guide](../.agents/skills/issue-lifecycle/SKILL.md) to run an issue
and [recovery guide](../.agents/skills/issue-lifecycle/references/recovery.md)
to clear a blocker.

- [Setup](#one-control-checkout) and [worker defaults](#worker-defaults-and-issue-overrides)
- [Pane tasks](#pane-tasks), [evidence](#typed-evidence-submissions) and [completion](#worker-completion)
- [Reviews](#separate-implementation-reviews), [verification](#deterministic-verification) and [merge](#parallel-development-and-serialized-integration)
- [Legacy states](#legacy-states) and [storage](#persisted-record-size)

## Ownership

Agenda holds the issue, Swamp its history and decisions, Git the branch and
Yinz the visible workers. Search Agenda before creating an item. Reuse category
IDs. Record the problem, reproduction and acceptance criteria in the note.
Only the controller records plan approval, merge authorization and CI waivers.
Each requires its own user decision.

## One control checkout

Keep `.swamp.yaml`, behaviors, workflows and state in one checkout. Use its
[launcher](../scripts/issue-lifecycle), pass `--control` to another copy or
use the same `--repo-dir` with Swamp. Let the launcher derive behavior names
from workspace and item IDs.

### Workspace configuration and prerequisites

Install Swamp, Agenda, Git, Python 3.11+ and the [build tools](../AGENTS.md#build-and-test).
Load `@yinz/issue-lifecycle` and `@yinz/agent`. Use a local Yinz session and
install the chosen provider.

The control checkout's `default` vault selects the Agenda workspace. If the
vault definition is missing, create it with
`swamp vault create local_encryption default --repo-dir "$control" --json`.
Set the workspace name on stdin.

```sh
swamp vault put default AGENDA_WORKSPACE --repo-dir "$control"
```

The value stays in ignored storage. The workspace ID appears in issue records.
Every operation checks it. `--workspace` asserts equality. Changing the vault
doesn't migrate issues. For manual queries, set `AGENDA_WORKSPACE` to match.

```sh
agenda --workspace "$AGENDA_WORKSPACE" --json item show "$item"
agenda --workspace "$AGENDA_WORKSPACE" --json item list --ready
```

Choose an unblocked, non-trashed task with readable assignments and
`recurrence: null` on each date. Reopen cancelled tasks. A cancelled
prerequisite still blocks dependents. A cancelled child releases its parent.

Claims and accepted decisions mark the item **in-progress**, including with
`--no-drive`. Decisions awaiting the user, failures and blockers mark it
**waiting**. Merge stays in progress through CI. Completion marks **done**
before cleanup. `drive` reconciles lost updates. `status` only reads.

### Worker identity and claims

Keep local `main` in one clean worktree. Use a separate branch of the same
repository for the issue. `start` selects the worker directory once.

| Starting location | Worker worktree |
| --- | --- |
| Control checkout on `main`, or anywhere with `--new-worktree` | `claim-new` creates or adopts `<primary checkout>/.worktrees/issue-<item>` on branch `issue-<item>` from local `main`. |
| Feature worktree or subdirectory | Its root. Detached HEAD is refused. |

The canonical path must be on the expected branch. Neither it nor
`.worktrees` may be a symlink. An existing branch without its worktree
blocks creation unless this issue's interrupted start left it behind.
Item numbers can collide across Agenda workspaces. Conflicting claims
are refused.

`yinz-issue-start` takes exactly one of `workerWorktree` or `newWorktree: true`.
Before adding a worktree or saving state, it reserves ownership in
`<git-common-dir>/yinz-lifecycle/worktree-owners.json`. Another issue may reclaim
a pending reservation only after the original start stops. Retrying the same
issue can replace its unsaved reservation elsewhere. Saving state makes the
claim permanent. Repeated `start` confirms any leftover reservation and prints
the existing state as JSON.

Every worker, revision, repair, restart and rollback replacement uses the
saved root. Pending tasks keep their configuration. After approval, `drive`
claims the recorded implementation branch or the branch checked out there.
It rejects `main`, detached HEAD and conflicting paths or owners before Git
preparation. Rollback reuses any retained implementation under the same
approval and merge rules. See [legacy states](#legacy-states) for missing origins.

### Worker defaults and issue overrides

Optionally create `.yinz/issue-lifecycle.json` in the canonical control checkout:

```json
{
  "agent": {"kind": "codex", "model": "your-model", "effort": "your-effort"}
}
```

`start` reads `agent` from the control checkout. Omit model and effort for
provider defaults. Unknown fields, empty strings and malformed configuration fail.

`agent.kind` accepts:

- A built-in agent: `claude`, `codex`, `muse`, `pi` or `agy`.
- An agent that a [plugin](AGENT_CLI.md#manifest-agent-plugins) registered with
  an `input` contract in the control pane's session. It must report its
  conversation at startup, before the first prompt.

A plugin kind needs a running session. `start` and `adopt` check it before they
create a worktree or Agenda item. Each worker launch checks it again. To list
the available kinds, read `prompt_kinds` from `yinz agent launch-support --json`.
A server that omits the field is too old for plugin workers. If the provider
rejects the model or effort, the task error includes Yinz's message.

The Git helper reads `verification` from the same file before fresh technical
review, conflict repair, verification and a new merge attempt.

| Key | Default | Meaning |
| --- | --- | --- |
| `baselineChecks` | `format` (`cargo x format --check`), `dependency-boundaries` (`cargo x test -p xtask --no-tests=warn -E 'test(=metadata::tests::current_workspace_respects_dependency_boundaries)'`), `lint` (`cargo x lint`) | Up to 16 `{id, command}` argv checks; `[]` opts out. |
| `rebaseProbe` | `true` | Check local `main` [before fresh technical review and on eligible repair](#pre-review-conflict-check), during verification and in the merge queue before reserving build slots. Set to `false` to disable these probes. The merge still rebases. |

`merge.concurrentGates` sets how many [queued merges](#parallel-development-and-serialized-integration)
test at once, 1 or 2. The default is 2. Use 1 if two gates overload the host.

The boundary check tolerates no matches on older branches. The rebased gate
still checks dependencies.

Use `start --input-file FILE` for an issue-specific override.

| JSON | Effect |
| --- | --- |
| `{"agent":{"effort":"your-effort"}}` | Change only effort. |
| `{"agent":{"kind":"claude"}}` | Switch provider. Supply model and effort again to override its defaults. |
| `{"agent":{"model":null,"effort":null}}` | Keep the provider and clear both overrides. |

The first saved `state.workerAgent` survives retries and later config changes.
Check it in status or the handoff. Direct workflow calls take a fully resolved
`agent`. Without configured defaults, supply a kind at start or use the
[explicit agent flow](#legacy-states).

Outside a Yinz pane, pass a file like this to `drive --input-file FILE`.

```json
{
  "agent": {"session": "development"},
  "control": {"session": "development", "paneId": "terminal_7"}
}
```

Add `permissionMode` or timeouts under `agent`. An explicit `agent.kind`
uses provider defaults for omitted model and effort. The driver saves
these settings for future launches. Existing tasks, reserved revisions and
`state.workerAgent` stay unchanged.

## Stages and evidence

A new issue goes from plan to approval, implementation, [parallel technical
and UX review](#parallel-reviews), verification, merge and completion. Each `drive` resumes pending work
first. It prints evidence and the next command on stderr and a JSON handoff
on stdout. The handoff binds state, plan or commit, reviews, recovery and
assignments. A changed binding invalidates it.

Use the [handoff table](../.agents/skills/issue-lifecycle/SKILL.md#drive-and-resume)
for each decision. The [launcher](../scripts/issue-lifecycle) maps flags to
[method inputs](../scripts/issue_lifecycle/decisions.py) and rejects conflicts
with `--input-file`. Pass the presented `--handoff` and the user's own words
where required. A worker's report cannot authorize the next step.

### Adopting existing work

Use [adopt](../.agents/skills/issue-lifecycle/SKILL.md#adopt-an-existing-worktree)
for committed work on a clean, unclaimed feature branch ahead of local `main`.
The launcher checks before creating an Agenda item. A repository and branch
marker identifies unfinished items on retry. `--item` selects an existing one.
`yinz-issue-adopt` rechecks the commit after claiming the worktree.

The user's request approves the controller's record of the work.
`state.adoption` records the request, origin, commit, plan version and skipped
stages (`plan`, `review_plan`, `implement`). Disclose those omissions in reviews
and outcomes. The reviewed HEAD must match the recorded commit. Repair goes
to an implementation worker. Rolling back to planning restores normal review.

### Planning generations and adjudication

Each [draft](../.agents/skills/issue-lifecycle/references/planning.md) gets
one correctness pass. Import archives the draft and saves the corrected
plan, review and checks together. Even with blockers, `drive` returns
`approve_plan`. Changed requirements start a new generation. Rollback to
`plan` starts a draft. Rollback to `review_plan` retains it. Versions increase.

A controller disposition requires source evidence and rationale. It applies
only to the matching plan, review fingerprint and generation. Only the user
can accept unresolved risk.

### User-directed plan approval

At `approve_plan` or legacy `authorize_plan_revision`, record explicit
deferrals against the current handoff.

```sh
scripts/issue-lifecycle --item "$item" approve --handoff "$handoff" \
  --request "$approval" --ignore "review_plan/$finding"
```

Repeat `--ignore` or use `--ignore-remaining` when directed. Bare approval
requires all blockers addressed. `deferredFindings` retains the unresolved
findings for implementation and both full reviews. Replacing the plan or
rolling back to approval or earlier revokes deferral. Legacy version-only
inputs cannot defer findings. Approval never waives verification.

## Pane tasks

### Placement and identity

The launcher resolves `YINZ_PANE_REF` with `yinz agent capture-controller`
before dispatch and follow-up drives. Only an absent ref permits inference
from `YINZ_SESSION_NAME` and `YINZ_PANE_ID`. Explicit control wins. A matching
ref refreshes its coordinates. Direct callers need saved or explicit control.
A missing pane, failed lookup or session mismatch blocks launch.

New workers use `--stack-for-ref` (legacy numeric control uses `--stack-for`).
The server places them in a separate tiled stack in the controller's current
tab without taking focus. Existing workers stay put.

`prepareTask` saves [pane metadata](PLUGIN_SDK.md#pane-metadata) in
`config.paneMetadata`. Spawn sets `yinz.lifecycle.worker` with the controller,
issue, role, task ID and behavior. The tag survives moves and restore.
Inspect it with `yinz action list-panes --json`. A retry reuses it.
A restart gets a new tag. The server must advertise `pane-metadata`.

### Startup and delivery

Pass `role`, `session`, `kind` and optional model, effort and `permissionMode`.
`startupTimeoutSeconds` defaults to 120 and `timeoutSeconds` to 600 per
observation. Check Codex, Muse and AGY hooks on the worker host with
`yinz hooks status --agent KIND`. For AGY add `--project-dir WORKTREE`.
All five events and the status command must be current. Muse and AGY need
a visible composer. The first acknowledged prompt binds the conversation.

Before spawning, save the task, launch ID and server incarnation. On resume,
query `yinz agent launch-status SAVED_ID --json` instead of spawning again.
Pending, unknown, mismatched and closed receipts block. Save the submission
ID before sending. Missing `prompt_delivery` means unknown. The first
prompt write, including a typed prefix, sets `started` even if it fails.
Draft clearing and preparation markers don't count.

An unresolved task blocks mutations and a second worker, except the
[UX review beside a technical one](#parallel-reviews). Run worker commands
in the foreground. Wait for the same conversation to settle before cleanup.
Retry cleanup independently. Leave blocked, failed and superseded panes
visible. See [recovery](../.agents/skills/issue-lifecycle/references/recovery.md#unresolved-tasks).

### AGY sandbox

Before implementation, repair or review, the controller compares HEAD and
branch with a Git probe in the worker's pane. Writers must also create
temporary files in the checkout's Git directory and shared metadata, objects
and branch directories. A failed probe withholds the assignment. Locate those
paths with `git rev-parse --absolute-git-dir --git-common-dir`, check access
and resume the same task.

The bundled Python 3 helper submits evidence or queries the receipt through a
private assignment socket. The controller runs Swamp with its own sign-in.
Both calls wait up to ten minutes for reconnection. After timeout recover
the controller, then retry. Only older assignments without a bundled helper
call Swamp directly.

### Human-intervention notifications

The launcher captures the controller's pane ref, ID, turn and watch cursor.
An observer follows that turn for a current structured question or confirmed
idle completion. Workers, intermediate handoffs and resolved decisions stay
quiet. Input expires a question. A replay gap ends observation.

The observer locks the issue then the receipt, rechecks ownership and calls
`notify-if-yielded` once per handoff and turn. A refusal releases the claim.
A lost reply retains it to avoid duplicates. Check
`.swamp/lifecycle-attention/errors.log` in the control checkout.

### Discard bases

`discard-agent` needs the user's request and the original dispatch state.
The behavior records `basis` and `stopEvidence` or reports each failed check.

- **Terminal failure.** Recheck the same submission for acknowledged failure
  or structured non-delivery with no acknowledgement, turn or background
  work. Fresh status must show the same identity idle, with no background
  tasks, draft clearing or pending submission.
- **Rejected launch.** A matching v2 receipt proves no execution or a cleaned-up
  exit. A structured legacy rejection qualifies only if it retained no resources.
- **Completed worker without usable evidence.** Confirm the recorded pane
  and conversation are listed and idle with no background work. The worker
  must have completed and its evidence must remain unapplied. A missing
  pane may have moved or survived the server. Only if observation fails and
  the operator verifies the stop may they supply `confirmedStopped: true`.
  The flag cannot override a running observation.

Discard leaves processes, panes, files and Git untouched. For uncertain
launches, transport failures or malformed responses, see
[recovery](../.agents/skills/issue-lifecycle/references/recovery.md#uncertain-delivery).

### Rollback persistence

Rollback saves intent before changing Agenda or assignments. A new
`rollbackId` invalidates downstream decisions even at the same phase.
It retains earlier prerequisites, ownership, Git changes and history.
Plan versions increase. Completed items reopen with descriptions intact.

The controller checks landed receipts under the repository lock. Merge
and cleanup retries reuse them. Superseding an assignment leaves its
processes running. Inspect `recovery`, `recovery-<id>` and `agent-task-<id>`
before [resuming](../.agents/skills/issue-lifecycle/references/recovery.md#rollback-and-restart).

## Typed evidence submissions

Before launch, the controller saves the task and opens `issue-evidence-<task UUID>`
in the control checkout. The immutable assignment binds the task, role, worker
configuration, prompt, requirements generation, dispatch snapshot, rollback,
plan version and review commit. `status` reports the submission alongside
lifecycle and provider records, using `beforeDigest` and `nextDigest` for states.

Contract 3 includes `evidencePolicy` in the digest. Drafts and their correctness
reviews use `brief-plan`. Other tasks use `medium-defects`. Replay and in-flight
assignments keep their original policy.

The prompt binds a manifest under `<git-common-dir>/yinz-lifecycle/assignments/<task UUID>/`
or, for AGY sandbox access, `<system temporary directory>/<task UUID>/`.
Directory mode is 0700 and files are 0400.

| File | Contents |
| --- | --- |
| `target.json` | Submission target: protocol, task ID, role, evidence behavior, control directory, assignment digest. |
| `snapshot.json` | The lifecycle snapshot the task was dispatched from (the `snapshot-<beforeDigest>` resource); packet `sourceRef` paths resolve against it. |
| `packet.json` | The deterministic review/repair packet; its SHA-256 equals `continuity.packetDigest`. |
| `evidence-template.json` | Role evidence with every required identity pre-filled (plan steps, prior-finding obligations, selected findings, blocking findings). A delta code review's steps carry its base review's conformance. An unedited template fails validation. |
| `evidence-schema.json` | The role's JSON Schema. |
| `verification.log` | Repair assignments with failed checks. Contains the baseline and plan check logs named in `lastFailure`, each labeled with its resource name and byte count. |
| `baseline.json`, `feature.diff`, `delta.diff` | Captured continuity endpoints and the decoded diffs, when present. Referenced diffs are read from the issue's `review-diff-<sha256>` files and must match the recorded digest and length. |
| `manifest.json` | Path, size and SHA-256 of every file. |
| `submit_evidence.py` | AGY only. A read-only copy of the control checkout's helper, verified against the manifest. |

Publication refuses changed files and regenerates missing ones only if the
bytes match. Assignments persist until removed, including by system temporary
file cleanup. Fill the template and use the helper path in the prompt.
AGY uses `$ASSIGNMENT_DIR/submit_evidence.py`. Other workers run the following.

```sh
python3 -I "$CONTROL_REPO/scripts/issue_lifecycle/submit_evidence.py" \
  --task-dir "$ASSIGNMENT_DIR" --assignment-digest "$DIGEST" evidence.json
```

The helper verifies the manifest and digest, reads the destination from
`target.json`, fills `taskId`, `assignmentDigest` and `role`, submits and
queries the receipt. The server fills `planVersion` and `commit` and rejects
mismatches. After a lost acknowledgement, query with `--status` before retrying.

| Exit | Meaning |
| --- | --- |
| 0 | Accepted receipt for this task. |
| 1 | Rejected, superseded or failed. Read the validation message. |
| 2 | Refused before sending. |
| 3 | Still open (`--status` only). |

`--print-commands` shows the calls named directly in contract 1 and 2 prompts.
Their submission file contains `taskId`, `assignmentDigest`, `role` and `evidence`.

```sh
swamp behavior run "$EVIDENCE_BEHAVIOR" submit \
  --repo-dir "$CONTROL_REPO" --stdin --literal-inputs --json < "$SUBMISSION_FILE"
swamp data query "behavior(\"$EVIDENCE_BEHAVIOR\") && name == \"submission\"" \
  --repo-dir "$CONTROL_REPO" --select content --single --json
```

Use the assignment's sanitized environment and `--literal-inputs` to preserve
source excerpts. The method checks the role schema and semantics before
publishing. Swamp resource schema mismatches alone produce warnings.
`rollbackOnFailure` protects this write. The method has no external side effects.

### Acceptance and import

Acceptance stores one durable receipt, even after supersession. Identical
replay returns the original. Different evidence conflicts. A worker can fix
validation errors during its turn. Final prose never substitutes for a receipt.

Import requires correlated completion, settled background work and current
requirements and Git state. A stable task event ID lets the controller resume
partial writes. A stale receipt remains in history.

- **Missing evidence.** With the user's request, `continue-agent {taskId, request}`
  asks the original conversation to submit its existing findings. Recovery
  checks for acceptance first. Identical requests reuse the continuation.
  Changed requests can start another submission-only turn. A missing, cleaned,
  active or replaced conversation blocks it.
- **Stalled background work.** After acceptance, two consecutive ordinary
  timeouts reporting only background tasks trigger `backgroundStall`. The child
  must be waiting on the submitted prompt or observing background work.
  `drive` repeats the blocked handoff until `resume-agent` records a new
  observation. Check the pane first if the foreground answer is unconfirmed.
- **Explicit exception.** Only the user's explicit authorization permits
  `accept-submission {taskId, request}`. It requires the current running task,
  matching accepted receipt and digest, current requirements and dispatch
  state, and a recorded stall, post-answer background work or `target_closed`.
  Implementation and repair also need a clean branch at the evidence commit.
  Use `resume-agent` for a completed child.

The exception records the request, reason, phase and background tasks before
ordinary import. Identical retries are harmless. A different request fails.
Resume interrupted imports with `drive` or `resume-agent`. The exception skips
pane cleanup. Inspect before closing. During an unresolved task, handle
startup and permission dialogs only. Never close or steer the worker to force
completion. See [recovery](../.agents/skills/issue-lifecycle/references/recovery.md#stuck-drive-or-reported-completion).

### Submission authority

Workers may call only their assigned submission method and receipt query.
Controller operations include decisions, rollback, restart, Git preparation,
merge, waivers and Agenda writes. Rollback and discard record intent and
close the evidence behavior before changing parent state. Closing and
submission share that behavior's lock.

The controller holds the issue and agent locks while waiting. Submission
must never acquire those locks or call waiting methods. Use the authorized
local format-2 filesystem datastore. Preflight rejects custom backends and
solo format-3, whose command-wide writer lease would block submission.
Never bypass sandbox permissions or create a second store. Atomic publication
covers process interruption. Durable writes add syncing for power loss.

## Worker completion

### Qualified completion after closure

Ordinary drive/resume observes the saved submission without repeating implementation.
Claude observation retries initial transcript absence and exact completion delivery
under an absolute deadline and the original process/conversation identity. A
linked answer plus positive registry idle can qualify a screen-thread closure
snapshot, provided no input or activity intervened. Accepted evidence remains
insufficient until execution is positively terminal and quiescent.

Validated passive permission samples from the same process/conversation preserve
an existing completion claim; they never establish completion or quiescence.
A matching normal SessionEnd freezes eligible facts before clearing the live
record. Duplicate shutdown, held exit and pane/tab closure preserve that frozen
proof and its original expiry. An explicit user close, including plugin
`PaneTabs Close`, can remove several related panes; each eligible worker is sampled
before any member is removed. New input, activity or replacement still blocks it.
A positively observed interruption remains retrievable as `interrupted` on the
original submission; it never supplies a successful retained proof or allows
accepted evidence to advance the lifecycle.

The same server retains at most 1024 closed proofs for 24 hours. The child checks
launch incarnation, session, provider, cwd, pane, conversation, submission and
saved turn identity, then saves the proof before publishing its result. Interrupted
publication resumes from that durable proof; normal parent import guards and
stable events still apply. Retained completion does not imply live availability.

Missing/legacy proof, expiry, eviction, restart, replacement, interruption and
unknown/background work remain blocked with their actual diagnostic. Inspect
saved identity and execution facts; do not infer success from receipt acceptance,
elapsed time, absence, raw Stop, end_turn or EOF. See [recovery](../.agents/skills/issue-lifecycle/references/recovery.md#completion-and-stale-run-diagnostics)
for contradictions between provider, worker and workflow records.

### Completion recovery and inconsistent run observations

After interruption, `drive` checks the original child's durable completion.
A matching receipt still needs a current assignment, conversation, submission,
requirements and commit. Resume partial imports and cleanup separately.

A timeout must be fresh and correlated. Check `failureKind` and `observedVia`.
Transport errors cannot reuse earlier responses. The
[retry table](../.agents/skills/issue-lifecycle/references/recovery.md#unresolved-tasks)
lists eligible phases, reasons and budgets. The eight-hour limit applies per
invocation. Elapsed time alone never makes a task stale.

`status` reads durable records even while `drive` holds the issue lock.
`workerObservation` and `diagnostics` identify inconsistent runs.
`parallelReview` reports the same for a UX review beside the current task.
`taskRecovery` recommends a command and reports alternatives, eligibility,
required authorization and the last error. Commands recheck their conditions.
Status never imports evidence or rewrites runs.

[Recovery cases](../scripts/issue_lifecycle/unit/fixtures/recovery_cases.json)
and [discard cases](../scripts/issue_lifecycle/unit/fixtures/discard_cases.json)
keep Python diagnostics aligned with the TypeScript controller.

## Structured evidence and operator inputs

The [launcher](../scripts/issue_lifecycle/decisions.py) maps flags to method
inputs. The [role schemas](../extensions/behaviors/_lib/lifecycle.ts) and
assigned [templates](#typed-evidence-submissions) define worker output.
Use full Git object IDs. Each implementation or repair returns the clean
issue HEAD and a summary.

- [Plan evidence](../.agents/skills/issue-lifecycle/references/planning.md)
  binds checks to final step IDs. Each check needs a unique lowercase
  `id` (letters, digits, `-`, `_`, at most 48 characters), `command` argv
  and `covers`. See [check command rules](#check-command-rules).
- [Review evidence](../.agents/skills/issue-lifecycle/references/review.md)
  binds findings to the plan and commit. Advisory `preliminaryChecks` report
  the command, result (`passed`, `failed` or `skipped`) and summary.
- [Operator decisions](../.agents/skills/issue-lifecycle/SKILL.md#review-and-authorization)
  bind the user's request to the handoff. The controller derives plan,
  commit and fingerprints. Stale handoffs, unknown or duplicate finding
  references and reused decision IDs with changed inputs fail.

### Separate implementation reviews

Technical review checks the change, callers, tests and each plan step.
Independent UX review runs even if technical review finds defects.
It must explain affected paths and limitations even for no material impact.
Apply the [review dimensions](../.agents/skills/issue-lifecycle/references/dimensions.md).

Both reviews must cover the same commit or a proven replay. Replacing the
technical review invalidates UX. UX rollback keeps matching technical evidence.
Ready-only rollback keeps both reviews and same-commit verification.

#### Parallel reviews

`drive` starts both reviewers of a commit together, each in its own pane, from
the same lifecycle state and `main` baseline. Neither sees the other's result.

- The technical review is the current task. The UX review waits in
  `parallel-review`, where its worker can submit evidence at any time.
- `drive` imports the technical result first. It then makes the UX review the
  current task and imports that. Recovery commands act only on the current task.
- If technical review blocks, `drive` publishes its handoff and marks Agenda
  `waiting` at once. The command returns when the current UX wait ends, at most
  one `timeoutSeconds` later, and doesn't retry it. The UX worker keeps running.
- The handoff's `parallelRef` identifies the UX review and its `status`:
  `working`, `accepted` (evidence waiting for import) or `stopped` with a
  `reason` and `paneId`. `drive` updates it when the UX wait ends.
  `status.parallelReview` diagnoses a stopped worker as `worker_stopped`.
- Discarding the technical task keeps the UX review for the next technical
  review of that commit. Rollback and restart supersede it, as do `repair` and
  `refresh` once the technical task is settled. They archive it as
  `agent-task-<id>`, leave its pane open and refuse its later evidence.
- The reviewers share the issue worktree. If uncommitted changes block the
  technical import, clean the worktree and rerun `drive`.
- UX review runs alone when only it is missing. It also follows technical
  review when a repair after failed verification or CI gives the roles
  different delta bases.

#### Review rounds

The first review by each role covers the feature. Present both reviews and
past attempts together at `address_review_findings`. Medium or higher findings
need a decision. Ignored findings stay unresolved. Unselected findings stay
pending. Merge sign-off can accept remaining findings. If checks haven't run,
record acceptance with `decide-review`, run them and reuse the same request
for `ready`.

One `implement_review_fixes` worker repairs selected findings directly.
Its checks join the approved checks under unique log IDs. Restart preserves
scope. Both roles review the delta in parallel. Each role compares
against its last reviewed commit or clean replay.

- `scope` binds the base, changed paths and prior obligations. Failed gates
  also bind both source fingerprints in `repairReviewBase`. A reason alone
  can preserve reviews for a pure rebase. Any edits then need full review.
- Apply the [delta rules](../.agents/skills/issue-lifecycle/references/review.md#delta-re-review).
  A prior ignore carries forward only within the same generation and rollback,
  for an unchanged persistent finding without reopening or a severity increase.
  Full review requires fresh decisions.
- A changed plan or requirements, missing evidence or explicit rollback to
  `review_code` or `review_ux` requires full review. Saved assignments keep
  their original schema.

**Rebases outside integration.** Git replays each commit onto the new base
and compares trees. A commit can be skipped only if applying it leaves the
tree unchanged. Moving `main` alone doesn't expand the repair scope.

`reviewReplay` records the proof. If a rebase separates technical and UX
reviews, both sources must reach the same base, commit and tree.
`reviewReplay.ux` stores the second proof. A clean prefix permits delta review
of later edits. Conflict resolution or unproven replay needs fresh reviews.
Verify again and obtain merge authorization for the new HEAD.

#### Auto-repair

`drive --auto-repair --request TEXT` records a standing user instruction
in `driver.autoRepair`. A pending request (`planVersion: 0`) binds at explicit
approval even with `--no-drive`. A later request binds to the approved plan.
A replacement plan, requirements refresh or rollback needs a new request.

`drive` records all pending blockers with `source: "auto_repair"` for up to
three rounds per plan and rollback. Stop earlier on scope change, reopening
or a persistent finding the worker disputed or left unresolved. Present
remaining risks and past attempts. Manual selection needs a fresh decision.

Legacy requests without `maxRounds` allow two rounds until explicitly renewed.
An unbound legacy request without a generation can bind only to version 1
of the initial generation. Renewal, restart and `--no-auto-repair` preserve
the round count.

## Review continuity and assessment

Each [assignment](#typed-evidence-submissions) binds requirements,
rollback, plan version, review fingerprints, packet digest and Git object
IDs. Contract 2 embeds packets and base64 diffs. Contract 3 references
read-only files. Keep the original digests on resume.

Before replacement, refresh or rollback, archive superseded reviews in
`reviewHistory`. UX-only rollback archives UX alone. Only the pair pinned
at repair can return after a proven clean replay. See [review rounds](#review-rounds)
and [prior finding obligations](../.agents/skills/issue-lifecycle/references/review.md#durable-implementation-review-continuity-assignment-contract-2).

Append to `rounds` by assignment ID. On resume, reconcile each reservation
with the published task. Only explicit `replaces` corrections change
attribution. A persistent finding alone cannot date its cause.

## Pre-review conflict check

After pending tasks, `drive` reads the current probe policy before each new
technical review. It compares clean issue HEAD with local `main`. Resuming
a dispatched review and starting UX review alone skip the probe.

- A conflict blocks before reviews or verification. The handoff names both
  commits and up to 20 JSON-escaped paths from the first conflict. See
  [path encoding](#merge-gate-evidence). Run `scripts/issue-lifecycle --item
  <id> repair` to probe again, record `lastFailure` and authorize an
  implementation worker to resolve the conflict. A persistent conflict
  needs another explicit repair.
- If clear, run `drive`. Without a recorded failure or confirmed conflict,
  repair needs a reason. Disabled and unavailable probes allow review.
  Invalid configuration blocks. Inspect any checkout change and restore the
  intended clean HEAD. Roll amended adopted work back to `review_code` first.
- [Verification](#deterministic-verification) and
  [integration](#parallel-development-and-serialized-integration) probe
  independently. Moving `main` alone does not restart review.

## Deterministic verification

After technical and UX review and decisions on findings, `drive` or `verify`
runs outside the merge lock. Invalid configuration blocks the run.

1. Unless disabled, the probe replays the branch onto local `main` without
   changing the checkout. It skips patches already on `main` and uses
   `git merge-tree --write-tree --merge-base` (Git 2.40+) for each remaining
   commit. Intermediate commits are unreachable. A conflict reports the first
   conflicting commit's paths. An unavailable probe, for example on a branch
   with merge commits, allows checks to proceed.
2. For the default gate, run the configured [baseline checks](#worker-defaults-and-issue-overrides)
   in order.
3. Run the approved plan's checks, then completed repairs' checks in order.
   The correctness pass must supply checks. Empty or cancelled checks cannot
   pass. See [legacy states](#legacy-states) for older plans.

Each check requires a clean issue branch at the reviewed commit and its own
real `target/`. Refusal, a dirty worktree or a change to HEAD or branch stops
the sequence. Other failures allow later checks to run. Each check records
duration, output and exit code. At one hour it times out without an exit code.
The helper stops remaining processes in the group after every check.

**Read the result.** The launcher writes the checklist to stderr, JSON to
stdout and exits 2 on verification failure. `verification` binds plan version,
branch and commit to the results. Older records can lack `baseline` and
`rebaseProbe`. Use the checklist's Swamp query for the exact behavior and log
name (`check-log-<verification id>-<check id>` or `baseline-log-<verification id>-<check id>`).
Every run stays in event history.

**Resolve failures.** A conflict or any failed check blocks `ready`. `drive`
neither retries a failed run nor launches repair on its own. Follow the
[recovery procedure](../.agents/skills/issue-lifecycle/references/recovery.md#review-and-verification-failures).
Without a reason, `repair` copies the failures to `lastFailure`. The controller
puts failed check logs in the worker's private assignment directory.
The worker may rebase for a conflict, a baseline failure already fixed on
local `main` or an explicit rebase request in the repair reason.

**Check freshness.** A new plan, adoption, review, repair, refresh or rollback
to `review_ux` or earlier invalidates verification. Rolling back just `ready`
retains it for an unchanged commit. [Integration](#parallel-development-and-serialized-integration)
probes again because `main` may move. The actual rebase decides.

## Development checks and the merge gate

Follow [repository policy](../AGENTS.md#build-and-test). Record commands,
results and coverage. Cargo build directories must resolve inside the
worktree or contain `{workspace-path-hash}`.

The gate checks dependency boundaries, integration features, generated protobuf
files, formatting, lint and the [regression inventory](CI_REGRESSIONS.md).
Separate [Python and Deno phases](CI_REGRESSIONS.md#local-checks) run the
tool tests and check required results. Install Python 3.12 and Deno 2.9 or
newer for the gate. The legacy bootstrap tests require Git 2.43.0 on Linux
x86_64. The gate reports each phase as passed or failed and continues through
unit tests, doctests and integration tests. Docker suites run separately.

Run `cargo x ci check` after rebase unless the user explicitly requests
one of these exceptions for the merge. Record the request and scope.

- **Focused gate.** Pass `{"focusedChecks":true}` at approval or adoption.
  Verification omits baselines. Integration reruns the approved plan and
  repair checks in order after rebase. All must pass. This option excludes
  waivers and the legacy bootstrap.
- **Waiver.** Record `skipCiRequest` and report the skipped gate.

Both still require separate `ready` authorization for the reviewed commit.

### Check command rules

The [policy](../extensions/behaviors/_lib/check_policy.ts) validates checks
at submission, including direct controller submissions. Correct rejected
evidence in place. Replay keeps the saved contract.

```json
{"id":"tabs","command":["cargo","x","test","-p","yinz-screen","-E","test(/^screen::screen_tests::tabs::/)"],"covers":["tabs"]}
```

- Run argv directly in the issue worktree. Put each argument in its own
  element. Avoid shell operators, shell wrappers, variables and `~`.
- Set variables with a leading `env NAME=VALUE`. Only `-i`, `-0`, `-v`,
  `-u`, `-C`, `-S`, `-a` and their long forms are allowed. Never override
  Cargo target or build directories. Even a search pattern containing
  `CARGO_TARGET_DIR=` fails. Omit the equals sign.
- Select a package, named target, test name or narrow filter. Workspace
  selectors, globs, universal filters and exclusions alone don't count.
  Integration tests also need `-j N` or `--serial`. Use `--no-capture`.
  With an explicit `--`, put all nextest options after it.
- Other allowed xtask checks are `build`, `format --check` and `lint`
  without `--fix`. Leave CI to the merge gate. Wrappers, aliases and
  direct binary calls follow the same rules. Never define Cargo aliases
  or pass Cargo config files in checks.

### Merge-gate evidence

Each attempt retains evidence in the shared Git directory:

| Path | Contents |
| --- | --- |
| `yinz-lifecycle/merges/<attemptId>.json` | Receipt with status, commits, CI result and failure. |
| `yinz-lifecycle/merges/<attemptId>/ci-check.log` | Complete CI stdout/stderr, surviving terminal and Swamp output. |
| `yinz-lifecycle/merges/<attemptId>/focused-check-<n>.log` | Output of the nth approved check at the receipt's rebased commit. |
| `yinz-lifecycle/merges/<attemptId>-restart-<n>/` | Logs of the nth discarded gate. |

A probe conflict leaves no gate log. The receipt names both commits and up
to 100 paths from the first conflict, plus the omitted count. Unusual names
appear as Python bytes literals. Focused receipts record approval,
verification ID, ordered commands, outcomes, exit codes and log paths.

Output also streams to Swamp `merge-log-<attemptId>`. Read the receipt's
`ci` summary, exit code, reported phases and first 50 failed tests.
`failedTestsTruncated` flags omissions. Missing phase markers never mean
success. Interruption leaves partial logs and a null exit code.

`restarts` lists discarded gates with their base, commit, reason and CI
summary. They are not failures. `previousAttempts` lists prior failures. `ci.recurringTests` identifies
repeated failures across issues. `mergeFailures` survives repair, rollback
and eventual merge. `repair` adds the summary and available log to
`lastFailure` for the implementation worker.

## Resource scheduling

From the issue worktree, run expensive builds, tests, lint and benchmarks
through the **canonical control checkout's** wrapper, including for branches
that predate the wrapper.

```sh
"$control/scripts/issue-lifecycle-resource" -- cargo x test -p yinz-server
```

Keep the original argv in plan and repair checks. Verification schedules
each check separately, starting its timeout after admission. Nested wrappers
reuse the reservation. Leave inspection, Git, evidence and conversations
outside the wrapper. Ordinary Cargo and the legacy bootstrap bypass admission.
If a sandbox blocks the wrapper or its lock files, run the command directly.

**Three slots per user** serve participating worktrees. A merge probes for
conflicts before reserving slots. A waiver skips admission and CI, leaving
the probe policy intact. Otherwise the first gate reserves two slots until
it finishes. The third remains available. A second gate runs beside it
without taking a slot, so two gates and a development command can overlap.
After 30 minutes a merge logs busy locks and proceeds with the slots
available. Cancelling a merge while it probes or waits allows `merge` to
resume the same attempt. Cancelling during the rebase or gate fails it.

**Diagnose contention.** Look for `lifecycle-resources` JSON on stderr or in
Swamp logs. `waiting` reports contention, `timeout` a merge proceeding despite
it. `start` and `finish` report class, `admissionMs`, mode, weights and fallback.
`finish` adds `executionMs`.

- Run `fuser -v /tmp/yinz-lifecycle-resources-$(id -u)/*.lock`. This also lists
  waiters and daemons. On Linux check `/proc/<pid>/fdinfo/` for a `lock:` line.
  `lslocks` may show an exited supervisor. Slots release on command exit.
  A command surviving a killed supervisor keeps its slot.
- Never unlink lock files. The user-owned directory requires mode 0700 and
  regular files require 0600.
- On Linux, inspect `systemctl --user status yinzlifecycle.slice` and the user
  manager's `cgroup.controllers`. Delegated CPU and I/O weights are 250 for
  development and 1000 for merge. Missing systemd support falls back to
  cooperative admission. Setup failure never retries the command.
- Set `YINZ_LIFECYCLE_RESOURCES=off` to disable admission and weights for the
  invoking process tree. Cancel and restart a waiting merge to apply it.
  Authorization, verification, locking, CI and isolated builds still apply.

## Parallel development and serialized integration

Plan, develop and review in isolated worktrees. Swamp serializes methods
per issue. Merges and [releases](../README.md#publishing-a-release) land in the order they join the
repository's merge queue. Two merges can test at once:

- The first rebases onto local `main` and runs its gate.
- The second rebases onto the first one's candidate and runs its gate at the
  same time. Its worktree has a detached HEAD until it lands. The issue
  branch stays at the reviewed commit.
- Later merges wait. Nothing tests on a waived merge or a release.

| Event | Result |
| --- | --- |
| The first passes | It lands. The second keeps testing and the third starts on the second's candidate. |
| The second finishes first | It waits. Once the first lands, a pass lands without another gate and a failure goes to repair. |
| The first fails | It goes to repair and rejoins at the back. The second discards its result and restarts on `main`. |
| The second conflicts with the first | It keeps its place. If the first lands, the conflict goes to repair. Otherwise the second tests on `main`. |
| `main` moves another way | Every running gate restarts. Ten restarts fail the attempt. |

A restart keeps the attempt, reviews and authorization. The repository merge
lock covers only the final check that `main` is still the tested base and the
fast-forward. Independent Git commands can still move `main`.

1. Reconcile any existing receipt. For a new attempt, validate the issue
   and checkouts, join the queue, then probe the reviewed commit against its base.
2. On conflict with `main` the branch stays attached and clean. Inspect the
   [failed receipt](#merge-gate-evidence). Run `repair` without input to pass
   the conflict to the worker. Require fresh technical and UX reviews,
   verification and merge authorization.
3. On a clean, disabled or unavailable probe, wait for [slots](#resource-scheduling),
   revalidate and rebase. If a rebase onto `main` stops mid-conflict, inspect
   the retained worktree. Only fast-forward after the authorized gate succeeds
   or the user explicitly waives it for this merge.

Completion requires local merge and `outcomeMet: true`. Otherwise keep the
issue open and record remaining work. Fetching, pushing, opening a PR,
remote merge, deployment and notifying others require separate instructions.

## Completion and follow-ups

After landing, `drive` rechecks the receipt and requirements, records the
commit, CI and review coverage, files follow-ups and completes the item.
Confirm the exact task and no generated items. Rerun `drive` after a lost
acknowledgement. Rolling back to `summarize` or a landed `merge` yields an
outcome correction handoff.

Low findings go to `state.reviewFollowUps`. The user may select one for
repair. Escalation to medium makes it blocking. Before completion, file
each remaining follow-up as a related Agenda task. Save a creation marker,
search by it on retry and verify the link both ways. Reuse the ID unless
Agenda confirms a purge. Failed creation or linking leaves the issue merged.

## Optional resource close-out

On explicit request, run `scripts/issue-lifecycle --item ID closeout` from
the pane to close. Merge and Agenda completion alone leave resources intact.

The recorded commit and issue branch tip must both be in local `main`.
Staged, unstaged or non-ignored untracked changes block cleanup.
Git removes the worktree, **including ignored files**, and its local branch.
The server then validates the captured `YINZ_PANE_REF` before closing the pane.

`resume-closeout` reuses Git progress and the saved pane ref. If no ref was
available, repeat `closeout` in the intended pane.

## Reusable Swamp extension

[Yinz agents](../extensions/yinz-agents.yaml) also run independently of
Agenda. Use one `@yinz/agent` behavior per task. Validate `yinz-agent-task`
with `swamp workflow validate yinz-agent-task`. Pass JSON to
`swamp workflow run yinz-agent-task --stdin`. Add `--repo-dir "$control"`
to both and `--json` for machine output.

```json
{
  "agentName": "review-example-1",
  "agent": {"session":"work","kind":"claude","cwd":"/absolute/worktree"},
  "prompt": "Review the changes against local main. Report findings without editing."
}
```

Direct behavior calls also accept `control: {session, paneId}` and
`paneMetadata`. Lifecycle workers require control identity.

| Method | Effect |
| --- | --- |
| `run {prompt}` | Save and dispatch once. |
| `status {}` | Read state. |
| `resume {}` | Observe the saved launch or submission. Unknown outcomes block. |
| `continue {id, prompt}` | Start a turn in the same conversation. Identical calls retrieve it. |

`state` holds identity, `observation` live status. `result` requires a
correlated completed turn with no background work. Final text is optional.

Prompts over 1 MiB use the worker's `.yinz-agent-prompts/` directory
(0700, files 0400). Publishing requires shared storage and hard links.
Each `promptArtifact` binds path, submission ID and digest. Verify the
digest before use. Retain files with submission history. On uncertainty,
resume without republishing or resending.

To test another checkout's behaviors, point `SWAMP_BEHAVIORS_DIR` at its
absolute `extensions/behaviors` path. Keep `--repo-dir` on the control checkout.

## Validation boundaries

Select checks under [repository test policy](../AGENTS.md#build-and-test).
See [Deno tasks](../extensions/deno.json) and the
[Python tests](../scripts/issue_lifecycle/unit/). From the repository root,
choose a module, for example `python3 -B -m unittest scripts.issue_lifecycle.unit.test_skill_links`.

The installed smoke tests in `test_swamp_smoke.py` require Swamp and Agenda.
They exercise interrupted handoffs, submissions, repairs and reviews on
disposable Git and data stores with fake Cargo gates. Run the real merge
gate for an authorized local merge.

### Live AGY lifecycle checks

Run these opt-in tests from a checkout already trusted by AGY. They use real
Gemini Helium Low turns (`gemini-helium-low`, effort `low`) and require installed,
signed-in AGY and Swamp, Agenda and Python 3.12.

```sh
cargo x build
python3.12 scripts/issue_lifecycle/unit/live_agy.py -v
```

Select `-k triage` for classification or `-k drive` to reach the first
approval handoff. Both use a private headless session, disposable issue
and temporary hook files. They reuse the AGY profile, so conversations
can appear in its history. Neither approves a plan or merges.

### Reproduce early and late conflicts

Run these focused checks from the repository root. The driver fixtures cover
early stops and a clean replay followed by a conflict on a different `main`.
The Python fixture creates a disposable Git conflict while holding the merge lock.

```sh
deno test --config extensions/deno.json --frozen --allow-read --allow-env \
  --filter pre-review extensions/behaviors/unit/issue_agents_test.ts
deno test --config extensions/deno.json --frozen --allow-read --allow-env \
  --filter 'failed baseline check or rebase conflict' extensions/behaviors/unit/issue_agents_test.ts
python3 -B -m unittest discover -s scripts/issue_lifecycle/unit -p test_git_ops.py \
  -k test_rebase_probe_lists_conflicting_paths_while_merge_lock_is_held
```

### Compare review rounds

Use the offline [continuity report](../scripts/issue_lifecycle/continuity_report.py).
Export all pages as `{results, limited:false}` with no next cursor. Each
record needs `modelName`, `name`, `specName`, `version`, `createdAt` and parsed
`content`. Include state, agent-task, driver, rounds, recovery and snapshot
versions. **Export each reviewer's dispatch state** as inline `before` or
the `snapshot-<beforeDigest>` resource. A compact task alone cannot establish
which repairs the reviewer saw. JSON and gzip are accepted.

```sh
python3 scripts/issue_lifecycle/continuity_report.py --normalize /tmp/export.json > /tmp/pilot.json
python3 scripts/issue_lifecycle/continuity_report.py \
  --baseline docs/evaluations/lifecycle-continuity/pre-change-sample.json.gz \
  --pilot /tmp/pilot.json
```

Normalization deduplicates assignments, omits prompts and retains source
digests. Keep the baseline frozen. Record timing limits in `timingLimitations`
and include `source` and `evidence` for quality observations. Repair closure
requires the first eligible review per role to match the repair commit and
include the completed decision. Older exports missing that link leave the
outcome unknown.

Compare the next 20 distinct eligible completions after the baseline.
Account for changed requirements, recovery, gate failures and elapsed waits.
Report missing follow-up and small samples. Claim improvement only for less
repeated work at comparable scope with no observed loss in defect detection
or safeguards.

The [paired review fixtures](evaluations/lifecycle-continuity/reviewer-results/)
compare four cases in two conversations. Both needed schema corrections.
The context-rich review also omitted a persistent finding until corrected.
These cases cannot establish general reviewer accuracy. After changing
a [pinned fixture](../extensions/behaviors/unit/fixtures/issue_review/),
repeat the blind review with fresh workers and retain the submissions and
corrections. [The tests](../extensions/behaviors/unit/issue_review_test.ts)
verify source identity and evidence.

## Persisted record size

Swamp loads whole records. To bound their size, store each decoded diff
once in `review-diff-<sha256>` and each dispatch state in `snapshot-<sha256>`.
State comparisons use canonical digests (sorted keys, SHA-256).

- `agent-task` keeps `beforeDigest`, then `nextDigest` and the accepted
  receipt during import. The evidence submission retains the original
  assignment state once.
- `parallel-review` holds a [UX review](#parallel-reviews) until it becomes
  `agent-task`, then is empty. Its `importDigest` names the state that includes
  the technical result.
- `driver` keeps compact implementation and revision tasks. A handoff
  carries `stateDigest`, a `lifecycle` summary, `assignmentRef` and
  `implementationRef`.
- `state.fingerprintAliases` maps compact review and decision inputs to
  their old fingerprints when diffs were inline. New reviews hash the
  compact form. Plan review fingerprints and packet digests are unchanged.

For an older issue run `scripts/issue-lifecycle --item N compact`, then
`drive`. Resolve pending rollback, tasks and reserved assignments first.
Compaction refuses changes to review or decision fingerprints, finding
identities, follow-ups, ignores or active repairs.

The command replaces inline diffs with references and moves task states
into snapshots, updating digest references. Finished recovery keeps its own
`before`, `next` and `reconciled` states. The evidence behavior derives the
compact assignment from its original submission, preserving rollback.
The old handoff is invalidated. `drive` presents a fresh one without
rerunning reviews. Repeating `compact` leaves compact records untouched.

## Legacy states

Resume saved contracts. Use `--handoff` for decisions. Any explicit
plan, commit or review fingerprint must match the handoff.

| Missing or old state | Recovery |
| --- | --- |
| No `workerWorktree` | Use the recorded implementation directory or control checkout. At `prepare_worktree` pass an explicit `worktree` and `branch` to `implement`. |
| No `workerAgent` or control identity | Supply `agent` with session and kind or `control` with session and pane ID, as needed. |
| Untagged worker | Keep its placement, configuration and cleanup rules. New tasks get tags. |
| Unlaunched task | Use `restart-agent` with control identity and the user's request. |
| Missing typed submission | Request a [supplement](#acceptance-and-import) from the same worker. A saved `applying` transition with state-changing `next` reconciles directly. |
| Launch without ID | Treat as uncertain unless a structured rejection retained no resources. |
| Detailed plan without `constraints` | Allow one automatic revision per generation. Later versions count as used. Another revision requires explicit `authorize_plan_revision`. Changed requirements restart with a brief draft. |
| No plan `checks` | Both reviews must pass their preliminary checks. Repair checks cannot erase failures. Disclose missing deterministic verification. |
| Pending repair plan | `drive` goes straight to repair. Import a running planner's result as guidance. Only approved checks count. Never restart the planner. |
| Decisions without generation or rollback ID | Ignores apply only to the original review pair. |
| Missing UX review | Continue to UX during implementation. At unmerged `ready`, get permission to roll back to `review_ux`, then review, verify and authorize again. |
| Active merge attempt | Check the durable receipt first. Reuse a landed result. An unlanded legacy attempt needs repair and fresh reviews. |
| `Invalid string length` or heap exhaustion | [Compact old records](#persisted-record-size). |
| Unpublished review schema can't be reproduced byte for byte | Inspect the task. On request, use `restart-agent` with control identity. Published assignments remain valid. |

### Legacy scoped merge bootstrap

The controller can use the private bootstrap adapter for one reviewed legacy
landing under a recorded scoped waiver and separate merge sign-off. The
qualification covers Linux x86-64, Linux 5.8 or later, Git 2.43.0 with files
refs, Python 3.12 and storage that honors flushes. Both Git checkouts and
the common Git directory must share one device so a single successful
`syncfs` covers the transaction. The
controller, approved check commands and hooks share the trusted OS user.
Use the existing canonical Swamp repo and Agenda workspace.

1. From the reviewed worktree, pin the reviewed full commit into a new
   private directory outside the Git checkouts. Pass the literal waiver
   recorded for that issue.
2. Run guarded `verify` or `drive --no-merge` and examine the recorded
   approved checks and omitted baseline IDs. Record `ready --no-merge`
   with the separate sign-off for that reviewed commit.
3. Invoke the explicit guarded merge in the foreground. It retains the
   issue, repository merge and worktree ownership protections. The full
   gate is recorded as waived. Review the exact rebased candidate from a
   second pane while the merge waits at the inspection checkpoint.
4. Read the checkpoint and its per-check logs and results. Confirm its
   full base and candidate OIDs, requirements and pin digests, checkout,
   and exact approved argv. Inspect the candidate by OID. Submit the
   matching attempt UUID, nonce and full candidate via `acknowledge` within
   15 minutes. The waiter consumes that response once and revalidates before
   preparing the compare-and-swap ref update.

```sh
python3.12 -I -B /path/to/reviewed/scripts/issue_lifecycle/legacy_merge_bootstrap.py pin \
  --control "$control" --bundle "$bundle" --source "$reviewed_commit" \
  --workspace "$workspace" --item "$issue_id" --waiver "$waiver"

adapter="$bundle/scripts/issue_lifecycle/legacy_merge_bootstrap.py"
manifest="$bundle/manifest.json"
python3.12 -I -B "$adapter" dispatch "$manifest" --item "$issue_id" verify
python3.12 -I -B "$adapter" dispatch "$manifest" --item "$issue_id" ready \
  --no-merge --no-drive --handoff "$authorization_handoff" --request "$merge_sign_off"
python3.12 -I -B "$adapter" dispatch "$manifest" --item "$issue_id" merge \
  --no-drive --skip-ci-request "$waiver"

# In a second pane, after inspecting the evidence and candidate.
python3.12 -I -B "$adapter" acknowledge "$inspection_file" "$attempt_id" "$nonce" "$candidate"
```

After direct `verify`, use guarded `drive --no-merge` to obtain the
authorization handoff. Follow the pinned commands in the handoffs for
authorization and integration. If a scoped verification check times out,
its checklist reports the elapsed time and the path to its retained log.
After a witnessed merge, use guarded
`drive --no-merge` or `summarize` to complete the issue through the same
pinned route. The waiter retains the lock through acknowledgement of the
guarded state write. Swamp and Agenda have separate write boundaries.

Keep the pinned bundle and the guarded worktree with its native lock. In
the common Git directory, `yinz-lifecycle/bootstrap/<attemptId>/` retains
the first-entry proof, inspection handshake, check results and logs,
reference-transaction journal, checkout durability witness and completion
intent. The old receipt location identifies the guarded reservation. After
an interruption, inspect the attempt and its observed refs and checkout in
`diagnostics.json` when available. Guarded `status` shows the retained
records directory and diagnostics in its `bootstrap` field. Missing or
conflicting evidence blocks progress even if main contains the candidate
or has returned to its old tip.
A surviving verified receipt with matching committed and checkout witnesses
can be finalized by explicit pinned integration without repeating Git writes.
Use the same pin and attempt for state reconciliation.

A loss before the parent Agenda launch leaves the item open. An interrupted
Agenda writer may have applied its write. Inspect the exact item and retained
intent through pinned replay. When the item is already done and the intent
matches, replay completes Swamp using the recorded outcome. A stopped writer
with an unchanged pending item requires fresh validation before retry. The
guarded procedure retains the issue worktree for inspection through completion.

Installed smoke selectors use disposable Git, Swamp and Agenda state. Use
`YINZ_SMOKE_REQUIRE_TOOLS=1` so missing Git, Python, Swamp or Agenda fails
qualification. The fixture copies the installed Swamp configuration into its
temporary directory so existing sign-in works and configuration writes stay
local to the test. Set `YINZ_SMOKE_SWAMP_CONFIG` to copy a separately provisioned
test config instead. Use `YINZ_SMOKE_DENO_DIR` for the offline module
cache when it differs from the local Deno cache and `YINZ_SMOKE_DENO_BIN`
when the installed embedded Deno executable is outside its default location.
Fixture success establishes
the procedure on disposable data. The actual landing requires the separate
manual checkpoint and passing checks on the exact real rebased candidate.
