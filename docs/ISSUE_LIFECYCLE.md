# Local issue lifecycle design and reference

Yinz uses Agenda for requirements, Swamp for durable lifecycle state and evidence,
and Git worktrees for local implementation and merging. Agent work runs in visible
Yinz panes through `@yinz/agent`. Typed behavior methods own state, workflow DAGs
orchestrate repeatable actions, and workers supply reviewed evidence.

The [lifecycle skill](../.agents/skills/issue-lifecycle/SKILL.md) owns normal
operator instructions and resume routing. Read its
[recovery reference](../.agents/skills/issue-lifecycle/references/recovery.md)
only when the driver reports a blocker. This document describes identity,
contracts, persistence and validation boundaries; the
[rule map](../.agents/skills/issue-lifecycle/references/rule-map.md) traces the
instruction reorganization and the determinism revision against their baselines.

```mermaid
flowchart LR
    A[Agenda issue] --> P[Draft a short plan]
    P --> PR[Revise once for correctness]
    PR -->|Explicit approval| I[Implement]
    W[Existing committed worktree] -->|adopt| R
    I --> R[Technical code review]
    R --> U[UX review on the same commit or its proven replay]
    U --> D[Consolidate findings]
    D -->|Clean or accepted| C[Deterministic approved checks]
    D -->|Authorized repairs| RF[One repair worker]
    RF -->|Review repair delta| R
    C --> M[Merge authorization]
    M --> Q[Wait for integration lock]
    Q --> B[Rebase onto local main]
    B --> V[Full CI gate]
    V --> F[Local fast-forward merge]
    F --> S[Outcome and Agenda completion]
    C -->|Failure| I
    B -->|Conflict| I
    V -->|Failure| I
```

## Ownership

| Record | Owner | Purpose |
| --- | --- | --- |
| Workspace and item ID | Agenda | Stable issue identity. |
| Item title and note | Agenda | Problem, requirements and acceptance criteria. |
| Plan, review and authorization | Swamp | Versioned evidence for proceeding. |
| Agent task and submission | Swamp and Yinz | Visible worker, provider conversation and exact prompt outcome. |
| State and events | Swamp | Resume point and transition history. |
| Source branch and worktree | Git | Implementation and isolated build artifacts. |
| Gate and merge receipt | Swamp and Git | What was checked and which local commit landed. |
| Delivered outcome | Agenda and Swamp | Whether the issue was resolved. |

Agenda descriptions remain human issue descriptions, rather than generated logs.
Issue capture uses an existing task where possible, searches before creating a
duplicate, and gives a new task a concise title and a note with the problem,
acceptance criteria and useful reproduction details. Project categories may be
reused by returned ID; automation has no dependency on fixed category IDs.

Operator actions (approval, merge authorization and close-out) belong to the
controlling workflow. `drive` adopts the recorded worker worktree itself; worktree
selection is an operator action only after accepted close-out cleanup or for a
legacy issue. Direct `triage`, `plan`,
`review-plan`, `review-code` and `review-ux` methods record evidence; they do not replace pane
workers. Neither input objects nor worker claims establish human authorization.
Existing authorization remains valid within its actual scope. Implementation
approval, merge authorization and a CI waiver are separate decisions.

### Human-intervention notifications

Before dispatch, the launcher sends the invoking pane’s full reference and expected
terminal ID to its session. The server checks ownership and the worker marker,
then captures the turn and pane watch cursor in the same screen dispatch.
A worker marker or a move before capture invalidates the inferred owner. Explicit control
settings survive a move. If only the turn is unavailable, the launcher keeps the
resolved owner and returns the handoff without arming an observer.
When the final handoff asks for a decision or reports a blocker, the observer
replays events since that cursor, then follows the live stream. A replay gap
expires the observation. A Claude background acknowledgement preserves a pending
completion while the controller remains on the pinned turn. An uncertain outcome
clears earlier yield evidence, including when a payload limit leaves only the
watched pane’s ID. The observer waits for a fresh structured question
or confirmed completion on that turn.

A question waiting for a person, or a completed turn at the idle prompt with all
background work finished, can trigger one in-app notification for the handoff and
turn. The observer takes the shared issue lock before the delivery receipt lock,
rechecks the current handoff, lifecycle state, driver owner, turn and live status,
and holds both locks through the bounded `yinz agent notify-if-yielded` request.
The owning server resolves the full pane ref and checks the controller identity
in the same screen dispatch that enqueues the toast. That dispatch also rejects
yield evidence superseded by a payload-limit event on the controller pane. A foreground question token
expires on intervening pane input or a changed wait. Pi input and selection dialogs
can issue a question token. Confirmations and legacy untyped Pi dialogs cannot.
A completion requires a successful outcome in the server’s history for the pinned
turn, the input revision from the latest idle read, and no pending background work.
If only the revision changed, the observer rereads status and retries once under
the same locks. Both attempts share a five-second deadline checked before enqueue.
Observers atomically replace the receipt under a stable lock, keeping every
controller’s claim for the current handoff. A refusal or failure to start the
notifier restores the previous receipt. A lost reply retains the new claim so a returning
controller cannot duplicate a notification that may already have been enqueued.

The driver records the controller even when the issue still needs a worker provider.
Older drivers use the owner in their worker settings. Resolving
the handoff during the turn keeps it quiet. Worker activity and intermediate
handoffs stay quiet.

Activation focuses the control pane. Delivery uses the pane’s full Yinz ref and
requires live agent reporting. Missing correlation or delivery failure leaves
the handoff available in the launcher output. Observer errors are recorded in
the control checkout’s `.swamp/lifecycle-attention/errors.log`.

## One control checkout

The canonical control checkout contains `.swamp.yaml`, local behavior code and
workflow definitions. All Swamp commands and storage use it, including commands
invoked from issue worktrees. Separate per-worktree stores would split history
and per-issue locking.

The [launcher](../scripts/issue-lifecycle) defaults to the checkout containing
itself; its absolute path or `--control` selects that checkout from elsewhere.
Behavior identity derives from workspace and item ID, hashing long workspace
names to fit Swamp's 64-character limit. Names are computed by the launcher.
Direct Swamp calls require `--repo-dir` naming the same control checkout.

### Workspace configuration and prerequisites

The control checkout's `default` vault stores `AGENDA_WORKSPACE`. Its checked-in
vault definition uses `local_encryption`; a missing definition can be created
with `swamp vault create local_encryption default --repo-dir <control> --json`.
The existing workspace value is stored with `swamp vault put default
AGENDA_WORKSPACE --repo-dir <control>` (stdin supplies the value). Values and
keys live in ignored local Swamp storage and need configuration in a fresh clone.
The workspace is a public identifier, visible in identity, state and events.

Every launcher operation reads this value, with no Agenda-current-selection or
missing/invalid-value fallback. `--workspace` only asserts equality, never
overrides it. Lifecycle methods, including direct workflow execution, verify it
against the issue workspace; integration checks before rebase and before merge.
Changing the setting does not migrate issues. A shell `AGENDA_WORKSPACE` variable
is only for manual Agenda commands after setup. Workspace identity and the item
are available through `agenda --workspace <workspace> --json info` and
`agenda --workspace <workspace> --json item show <id>`; configured workspace and
returned item ID identify the issue.

The lifecycle reads the Agenda fields it uses across JSON schema versions. It
checks the requested item ID, title, note, task kind, status and completion
state, Trash state, and whether the task is blocked.
Assignments must be readable. Every date assignment must explicitly report
`recurrence: null` for the task to be eligible. Pending, in-progress and waiting
tasks can enter or resume the lifecycle when their prerequisites are satisfied.
Cancelled tasks must be reopened first. Completed tasks are accepted only by
operations that explicitly handle completion or rollback. For a blocked issue, the
controller lists unfinished prerequisites and open child tasks by ID and title
when Agenda supplies relationship details. A cancelled prerequisite still blocks
its dependents. A cancelled child no longer blocks its parent.

The controller marks a confirmed claim **in-progress**. An open issue changes to
**waiting** at a handoff requiring human action, including ordinary approvals and
blockers. A failed direct worker run or resume also returns the issue to
**waiting**. Accepting a decision resumes **in-progress**, including with
`--no-drive`. An authorized merge stays in progress through CI. An interrupted
attempt waits for inspection. Completion marks the task **done** before optional
close-out. Rollback that reopens a task resumes status tracking. The controller
rechecks the live status on subsequent actions, so a lost status update can be
retried by running `drive`. The launcher's `status` command only reads records.

These queries use the configured Agenda workspace.

```sh
agenda --workspace "$AGENDA_WORKSPACE" item list --status waiting
agenda --workspace "$AGENDA_WORKSPACE" item list --status in-progress
agenda --workspace "$AGENDA_WORKSPACE" --json item list --ready | jq '.items[] | select(.status == "pending") | {id, text}'
```

The last query lists unstarted, structurally ready tasks. Agenda's `pending`
list filter also includes in-progress and waiting tasks. Use the lifecycle
handoff for the decision or recovery command and `agenda --workspace
"$AGENDA_WORKSPACE" item history ID` for previous titles and notes.

Installed Swamp loads `@yinz/issue-lifecycle` and `@yinz/agent`. Python 3.11+,
Agenda and Git must be on `PATH`; verification needs normal Yinz build
prerequisites. Pane tasks need installed `yinz`, a running local session and the
selected provider. With a saved worker choice, `drive` infers the session from
the controlling pane; outside that environment supply `agent.session` and control
identity. Installed command help defines unfamiliar flags;
JSON is the machine-read format. Input evidence files are issue-scoped to prevent
concurrent overwrites; paths and text are arguments, never issue text interpolated
into shell programs.

### Worker identity and claims

`start` selects the worker worktree in one of two ways:

- From the control checkout on `main`, or anywhere with `--new-worktree`, it
  creates or adopts the canonical `<primary checkout>/.worktrees/issue-<item>` on
  branch `issue-<item>` from local `main` (the `claim-new` Git action). An
  existing path is adopted only when it is that worktree on that branch; a
  symlinked `.worktrees` or issue path, an existing branch without the worktree
  (unless this issue's own interrupted creation left it), or another issue's
  claim is refused before any write. The pending claim is written before
  `git worktree add`, so an interrupted creation is adopted on retry.
- From a feature worktree, including a subdirectory, it claims that worktree
  root. A detached HEAD is refused.

`yinz-issue-start` records the canonical `workerWorktree`; direct workflow calls
supply exactly one of `workerWorktree` or `newWorktree: true`. Before state is saved, the issue claims
the worktree in `<git-common-dir>/yinz-lifecycle/worktree-owners.json`. A worktree
or branch claimed by another issue is refused. `start` prints a JSON document on
stdout. Item numbers name the canonical path, so an item number reused in another
Agenda workspace is refused with the existing ownership message.

A claim is pending until state is saved, then permanent: one worktree serves one
issue. Another issue's `start` reclaims a pending claim only when the original
start is no longer running. A same-issue retry replaces its own pending claim
elsewhere. Repeated `start` returns existing state unchanged and confirms a
leftover pending claim. Later invocation directories do not change worker origin.

Every new role, revision, repair, restart and rollback replacement uses that
saved directory. Pending tasks retain their original configuration. After plan
approval, `drive` adopts the recorded worktree and its branch (the recorded
implementation branch, or the branch checked out there), rejecting `main`, a
detached HEAD and a conflicting path before Git preparation, and upgrades the
start claim to worktree/branch ownership. After a rollback to plan or approve it
reuses the implementation the rollback kept. Branch, approval and merge checks
still apply. Resume and repeated `start` do not invent an origin; see
[Legacy states](#legacy-states) for issues without `workerWorktree`.

Local `main` must be checked out in exactly one clean worktree; the issue uses a
different local branch in the same repository. Worker origin is spawn-directory
selection. The earlier [execution-boundary experiment](plans/issue-26-checkout-boundary-proof.md)
is superseded historical research, not a gate.

### Worker defaults and issue overrides

Optionally create `.yinz/issue-lifecycle.json` in the canonical control checkout:

```json
{
  "agent": {"kind": "codex", "model": "your-model", "effort": "your-effort"}
}
```

Supported kinds are `claude`, `codex`, `muse`, `pi` and `agy`. Model and effort
are provider-defined strings; omit them for provider defaults. Unknown fields,
unsupported kinds, empty strings and malformed configuration are errors. The file
is always read from `--control`, even when invoked in another worktree: `start`
reads `agent`, and the Git helper reads `verification` before fresh technical
review, when rechecking a pre-review conflict for repair, at verification time
and when a new merge attempt acquires the repository lock.

The optional `verification` object configures checks every verification runs
before the plan's checks:

| Key | Default | Meaning |
| --- | --- | --- |
| `baselineChecks` | `format` (`cargo x format --check`), `dependency-boundaries` (`cargo x test -p xtask --no-tests=warn -E 'test(=metadata::tests::current_workspace_respects_dependency_boundaries)'`), `lint` (`cargo x lint`) | Up to 16 `{id, command}` argv checks; `[]` opts out. |
| `rebaseProbe` | `true` | Check local `main` [before fresh technical review and on eligible repair](#pre-review-conflict-check), during verification and under the merge lock before reserving build slots. Set to `false` to disable these probes. The locked rebase still runs. |

The boundary check passes `--no-tests=warn` through to nextest: a branch based
before that test existed matches no test, which nextest otherwise fails with
exit 4, and the merge gate still checks the boundaries on the rebased commit.

Test fixtures commit `{"verification":{"baselineChecks":[],"rebaseProbe":false}}`
(or keep the probe) so verification never runs Cargo.

`start --input-file` accepts an optional `agent` override. For example, save
`{"agent": {"effort": "your-effort"}}` in an issue-scoped JSON file to change only
effort. `{"agent": {"kind": "claude"}}` changes provider and clears inherited
model and effort; supply either field explicitly to select it for the new
provider. `{"agent": {"model": null, "effort": null}}` clears both to provider
defaults while keeping the configured kind. Without configuration, supply a
kind in the start override or retain the existing explicit-agent flow.

The resolved choice is saved as `state.workerAgent` with initial state creation,
before the worktree claim is confirmed. Repeated or interrupted starts retain
that original selection. Configuration changes apply to newly started issues.
Status JSON and readable handoffs show the saved choice. Direct start workflow
calls accept an already resolved `agent` object; they do not read the launcher
configuration or apply partial overrides.

Start captures the choice. Drive launches the planner. In a controlling Yinz pane:

```sh
scripts/issue-lifecycle --control <control> --item <id> start --input-file /tmp/issue-<id>-start.json
scripts/issue-lifecycle --control <control> --item <id> drive
# Later resumes use the saved choice and identity.
scripts/issue-lifecycle --control <control> --item <id> drive
```

Outside a pane, use `drive --input-file /tmp/issue-<id>-drive.json` with
`{"agent": {"session": "development"}, "control": {"session": "development", "paneId": "terminal_7"}}`.
Launch options such as `permissionMode` and timeouts may accompany the session.
An explicit `drive.agent.kind` retains the existing replacement behavior: supply
the desired model and effort there or omit them for provider defaults. The driver
persists explicit settings for future workers without changing `state.workerAgent`.
Pending workers and saved revision assignments always retain their original
configuration. No model or effort is hardcoded.

## Stages and evidence

`@yinz/issue-lifecycle` implements the lifecycle. Entry workflows are
`yinz-issue-start`, `yinz-issue-adopt`, `yinz-issue-drive`, `yinz-issue-verify` and
`yinz-issue-merge`.
New issues start in `planning`, followed by `approved`, `implementing`,
`ready`, `merged` and `done`. Historical `triaging` and `classified` states
resume pending work before planning. The `triage` rollback target restarts
planning and clears classification. No rollback requires classification. The skill routes phases using current evidence and
pending work, rather than treating a phase alone as permission to advance.

The repository skill at
[`.agents/skills/issue-lifecycle/SKILL.md`](../.agents/skills/issue-lifecycle/SKILL.md)
drives the lifecycle. Use `drive` for ordinary start/resume flows and after
restart or rollback recovery. Each task runs in a visible Yinz pane and
submits role-specific evidence directly to its assigned `@yinz/issue-evidence`
behavior. Swamp validates and durably acknowledges the submission before the
worker finishes. Final chat text is presentation and is never imported as evidence. The controller
records human authorization and performs deterministic lifecycle operations; it
does not replace pane workers with headless agents or inline agent work.

`drive` runs to a concrete handoff or blocker. The launcher prints readable
evidence to stderr and one handoff JSON object to stdout; the behavior also logs
the readable result and publishes `handoff`. Its fields include identity/status,
the lifecycle state's canonical digest (`stateDigest`) and a small `lifecycle`
summary (issue identity, phase, plan version, rollback, merge authorization and
attempt), plan version or commit, fingerprints, the worker (`assignmentRef`) and
delivered implementation (`implementationRef`) by identity, recovery identity,
decision, an optional `requirementsChange` and presentation, which ends with a
`Next:` line naming the exact launcher command. A handoff never embeds the
lifecycle state or tasks; see [Persisted record size](#persisted-record-size). Decisions are
`authorize_plan_revision`, `approve_plan`, `address_review_findings`,
`authorize_merge`, `integrate`, `summarize`,
`resume_closeout`, `complete` and `blocked`. A saved `approve_review_fixes`
handoff from before repair planning was retired still parses; the next `drive`
replaces it (see [Legacy states](#legacy-states)).
`prepare_worktree` appears only after accepted close-out cleanup or for a legacy
issue without a recorded worker worktree, since drive adopts the recorded one.
Completed handoffs keep their identity across resume; changed state or
assignments invalidate them.

Each human decision is one launcher command bound to the presented handoff id
(`--handoff`, never filled automatically) and the user's actual words
(`--request`/`--request-file`), plus `--repair`/`--ignore`/`--ignore-remaining`
for review findings, `--ignore`/`--ignore-remaining` on `approve` for plan
findings and `--auto-repair`/`--no-auto-repair` on `drive`. The behavior derives plan
versions, fingerprints, repair IDs and commits from that exact current handoff
and rejects a stale one. Decision commands and `adopt`, `implement`, `repair`, `refresh`,
`resume-rollback` and `merge` then continue with `drive` unless `--no-drive`.
Only after `ready` or `drive`, when drive yields an authorized `integrate`
handoff with no existing merge attempt, does the launcher (not drive, which holds
the issue lock that `integrate` needs) run merge once and drive again, unless
`--no-merge`. Other chained commands stop at an `integrate` handoff even when it
is authorized, as after `decide-review` on a legacy `ready` state with a merge
authorization or `resume-rollback` that finishes a rollback to `merge`; the
`--skip-ci-request` waiver is likewise accepted only by `ready`, `drive` and
`merge`. An existing attempt is never re-run automatically. Because the merge's
CI gate can last hours, controllers run `ready`, `drive` and `merge` in the
background or with long timeouts. Chained commands print exactly one handoff JSON on stdout, and
exit with the merge's code if an automatic merge failed. Rollback,
`restart-agent`, `continue-agent`, `discard-agent` and `closeout` never chain:
surviving workers are inspected first, and close-out closes the requesting pane.

The driver supplies role-specific prompts and validates results against the
original task and current issue, plan and commit before import. Implementation
returns the clean worktree's full committed HEAD. Reviews contain actual evidence.
`implement`, `review_code`, `review_ux` and `implement_review_fixes` roles
require current-plan approval and preparation. New `plan_review_fixes`
assignments are refused; a saved one still imports.
A completed provider turn alone does not establish code correctness.

### Adopting existing work

`adopt` attaches a worktree whose work is already committed. The launcher first
checks that the worktree is clean, on a feature branch with commits ahead of
local `main`, and not claimed by another issue. It then creates the Agenda issue
(or uses `--item`), because the issue behavior is named after its item. The note
carries a marker derived from the repository and branch, so a retry finds an
unfinished issue instead of creating another. `yinz-issue-adopt` then runs
`start` for that worktree and the `adopt` method, which verifies the commit again.

The controller's record becomes the plan, because technical review reports on
plan steps and verification runs plan checks. `state.adoption` holds the user's
request, worktree, branch, commit, plan version and skipped stages (`plan`,
`review_plan`, `implement`). The request is also the plan's approval. No plan
review is recorded, and handoffs, both reviewers' prompts and the final outcome
say that these stages were skipped and that nobody reviewed the plan.

`drive` requires the recorded commit at the clean worktree HEAD and runs the
[pre-review conflict check](#pre-review-conflict-check) before dispatching
`review_code`. An explicit repair for a conflict, failed verification or failed
merge gate goes to an ordinary `implement` worker. Rollback to `implement` or later works without a
plan review. Rollback to `review_plan` or `plan` restores the real stage; once a
plan review is recorded, the plan no longer counts as adopted.

### Planning generations and adjudication

The planner writes one sentence for the desired outcome, lists only required
constraints and gives a few short implementation steps. The `review_plan`
worker checks the draft against the issue and relevant source once. It corrects
the draft directly, leaves sound text alone and supplies focused verification
commands separately. It reports only correctness problems it cannot resolve.
The controller includes the planning instructions with each assignment so a
worker in an older checkout receives guidance matching its evidence template.

The review names the draft version. Its import archives the draft, advances the
version and records the corrected plan, checks and matching review together.
`drive` then returns `approve_plan`. Even with blockers it never sends this plan
back to the planner. Repeated calls reuse the handoff. Resolve supported findings
or record the user's explicit deferral before approval. Implementation and merge
still need separate authorization.

Refreshing changed requirements starts a new generation. Explicit rollback to
`plan` starts a fresh draft and rollback to `review_plan` repeats the correctness
pass on the retained plan. Version numbers keep increasing. Older detailed plans
follow the [legacy rules](#legacy-states).

Controller dispositions are stored separately from the original review and apply
only to the matching plan and review fingerprint. That fingerprint fences plan,
review and requirements-generation changes. Stale adjudication and mutations
during unresolved workers or saved reservations are rejected. Rollback retaining
a review retains its applicable dispositions; removed or changed reviews cannot
use them. Supported dispositions require source inspection and an explained
judgment. Accepting unresolved blocking risk is user direction, never a
controller disposition, and never becomes a resolution. For a brief plan, the
`approve_plan` handoff lists each disposition that applies to the current review
with the finding's ID, reported severity and rationale, so the user sees what the
controller resolved, rejected or downgraded before approving.

### User-directed plan approval

The user can always decide that a reviewed plan is sufficient despite its
findings. At the current `authorize_plan_revision` or `approve_plan` handoff,

```sh
scripts/issue-lifecycle --item <id> approve --handoff <handoff-id> \
  --request '<the user's approval and decision to defer the findings>' \
  --ignore review_plan/<finding-id> [--ignore review_plan/<finding-id> ...]
# or --ignore-remaining for every unresolved blocking plan finding
```

records that decision and continues with `drive`. The behavior derives the
plan version and review fingerprint from the handoff, rejects a stale or
mismatched one, and requires every unresolved blocking finding to be
resolved, adjudicated or named; `--ignore` may also name unresolved lower
findings so reviewers see them. Bare `approve` with blocking findings is still
refused, and its error names the findings and this decision. Legacy
`{planVersion, request}` inputs cannot defer findings.

The approval stores `deferredFindings`: the handoff id, review fingerprint and
a copy of each deferred finding as it stood. The original plan review and
dispositions are unchanged, so effective findings stay unresolved, and the
lifecycle event snapshot keeps the decision for audit. While that approval is
current, handoffs list the deferred findings and the user's request,
implementation workers account for them within the approved plan, and full
code and UX reviews revisit each one against the committed change and report
one that still applies as an ordinary finding. Delta re-reviews only check
their repair diff, so the full review before them carries that obligation.
Rolling back to `approve` or earlier, or a new plan version, revokes the
approval and its deferral together.

Only the user may defer a finding. Neither a revision nor a repeated `drive`
grants that authorization.

### User agency and operational prerequisites

Review findings are discretionary: the user may accept any of them, with the
decision bound to the presented handoff and recorded with the user's words.
Plan findings are deferred with `approve --ignore`, implementation findings are
ignored with `decide-review --ignore`/`--ignore-remaining`, and merge sign-off
with `ready` accepts whatever remains for that commit. Accepted findings stay
unresolved and visible; low implementation findings remain follow-ups.

Operational prerequisites are not findings and no decision flag waives them:
unresolved worker tasks or saved assignment reservations, an incomplete
rollback, stale handoffs, evidence that fails validation or no longer matches
the plan, commit or requirements, changed Agenda requirements, a missing plan
review or current code and UX reviews, failed verification checks, and active
merge failures. Resolve them through `drive`, recovery, `repair` or rollback.
Full merge CI is skipped only with the separate explicit `--skip-ci-request`
waiver, and plan approval or finding acceptance never authorizes merge.

Optional `planningContext` retains feedback, accepted decisions, earlier
plans/reviews, revision summaries and adjudications. History informs reasoning
but never satisfies current review or approval gates. The authoritative
[planning standards](../.agents/skills/issue-lifecycle/references/planning.md),
[review standards](../.agents/skills/issue-lifecycle/references/review.md) and
[Yinz review dimensions](../.agents/skills/issue-lifecycle/references/dimensions.md)
define worker obligations, response/reopening evidence and existing-field citation
conventions.

Existing records need no bulk rewrite: new fields are optional, and saved prompts
and snapshots are kept. Already-applied lifecycle state stays historical evidence.
Older pending tasks and plans are described under [Legacy states](#legacy-states).


## Pane tasks

For `drive`, `agent` and `restart-agent`, the launcher resolves `YINZ_PANE_REF`
with `yinz agent capture-controller --pane-ref "$YINZ_PANE_REF" --json`.
Screen verifies the controller’s current session and terminal pane ID. With no full ref, it uses `YINZ_SESSION_NAME` and
`YINZ_PANE_ID`. An unresolved full ref disables automatic inference for that
invocation. An explicit controller takes precedence. When its full ref matches
the invoking pane, the launcher refreshes its coordinates. A later provider
selection can reuse the controller saved by the previous drive.
The launcher carries the full reference into follow-up drives and resolves it
again before dispatch. New workers use `--stack-for-ref` so the owning server
resolves the controller when it places the worker. Legacy numeric controls use
`--stack-for`. Across issues, workers join a separate tiled stack
owned by that controller. The active layout places the stack in one slot.
Revisions, repairs and restarts follow the control pane's current tab. Existing
workers stay in their tabs. Stack spawning preserves keyboard focus.

The launch also tags each worker pane with a `yinz.lifecycle.worker`
[pane metadata](PLUGIN_SDK.md#pane-metadata) entry naming its controller,
issue, role, task ID and `@yinz/agent` behavior. It is written by the same
`agent spawn` request (`--metadata`), so the worker is never placed untagged.
The entry follows the pane across moves and restore and shows in
`yinz action list-panes --json`. `prepareTask` derives the entry and saves it as
the task's `config.paneMetadata`, so a resumed or recovered launch sends the
same bytes. A restart or repair is a new task with its own entry. The tag is
not an agent setting: `drive` ignores it when comparing resumed settings, and
`agent` inputs cannot supply it. Launches require a server that advertises
`pane-metadata`. A worker saved before tagging keeps its untagged configuration.

Direct lifecycle callers must supply control identity. `drive` accepts it
alongside `agent`. Outside a pane environment, saved or explicit identity is
used. Missing panes, lookup failure or session mismatch block new launches;
there is no automatic-placement fallback. Existing tasks retain original
configuration.

Agent inputs are `role`, `session`, `kind`, optional `model`, `effort`,
`permissionMode`, `startupTimeoutSeconds` and `timeoutSeconds`. Kinds are `claude`,
`codex`, `muse`, `pi` and `agy`; default startup timeout is 120 seconds and each
task observation defaults to 600 seconds. Omitted optional values preserve
provider defaults; no automatic permission bypass is selected.

Codex, Muse and AGY require current, fully wired hooks. Check them on the
worker host with `yinz hooks status --agent KIND`. AGY preflight includes
`--project-dir WORKTREE` so it checks the worker's project hooks. Install missing
hooks explicitly. AGY requires a current `status-command` line as well as all
five events. Reinstall scripts older than v18 using the intended Yinz binary
so the status command and lifecycle hooks share its absolute path.
Fresh Muse and AGY workers need a visible composer and bind
their conversation on the first acknowledged prompt. Resolve workspace trust
and permission dialogs deliberately.

For AGY, the controller runs the submission helper while it waits for the
worker. The worker invokes the usual helper command. A Unix socket in the
private assignment directory accepts evidence and receipt queries for that
assignment only. The controller runs Swamp with its own sign-in. The worker
needs Python 3 and access to the temporary assignment directory. If AGY asks
permission to run the helper, resume the same task after approval. Both submission
and `--status` wait up to 10 minutes for the controller to reconnect. On timeout,
retry after recovery. Only assignments without a bundled helper fall back to
running Swamp directly.

New AGY implementation, repair, code review and UX review workers receive a
separate Git check in the same pane before the assignment. The controller
compares the reported HEAD and branch with its own inspection. Implementation
and repair also check that temporary files can be created in the worktree's
Git directory and the shared metadata, objects and branch directories.
If the check fails, the controller withholds the assignment. In a linked
worktree, run `git rev-parse --absolute-git-dir --git-common-dir` on the host
to locate metadata outside [AGY's terminal sandbox](https://antigravity.google/docs/sandbox/?tab=cli).
Check access for the worker and resume the task to retry the failed check.
A permission dialog or interrupted observation resumes the original submission.

The controller saves the task before dispatch; the reusable behavior saves launch
intent before spawn and unique submission ID before prompt. Unresolved tasks
exclude mutations and second workers. Background work requires a further
observation of the same conversation's final idle answer before success. Workers
are told to run every command in the foreground and not to start background jobs.
Accepted evidence and completion precede guarded pane cleanup. Cleanup retries separately
without evidence replay. Failed, blocked, superseded and unusable-result panes
remain visible; closing the last worker releases the region. Conditional
recovery procedures live in the recovery reference.

`prompt_delivery` is optional: missing means unknown, even if older response text
says the prompt was not sent. Text alone cannot authorize unsent recovery.
`started` is recorded before the first actual prompt write, including a typed
prefix, and is never downgraded even when that write fails. Preparation marker
and clearing writes do not count as prompt delivery. Structured non-delivery
recovery requires updated server responses and behavior code; older tasks without
that evidence use explicit rollback or restart.

### Discard bases

`discard-agent` takes the operator's actual `request` and refuses unless lifecycle
state still equals the task's dispatch snapshot (compared by canonical digest). The behavior verifies one of
three bases itself and records it with its stop evidence (`basis`, `stopEvidence`)
on the task; a refusal names every failed condition for each basis.

| Basis | Verified by the behavior | Attestation |
| --- | --- | --- |
| Terminal failure | Correlated acknowledged `failed` (including `StopFailure`), or structured `prompt_delivery: "not_sent"` with no acknowledgement, turn or background work. The child re-waits the original submission, then fresh status must show the same pane, session, provider and conversation idle with no background work and no `clearing_draft` or `pending_submission`. The failure response stays separate from fresh status. | Not used. |
| Rejected launch | A matching version-two launch receipt proving non-execution or process exit with completed cleanup, or a legacy structured rejection retaining no resources. | Not used. |
| Completed worker without usable evidence | Completed phase and outcome, no background work, recorded pane, conversation and submission, evidence not applied. The child's `confirm_stopped` freshly observes the pane listed in its session and idle in the same conversation with no background work. A pane missing from the session's listing is not stop evidence: `warp-pane` and `warp-tab` move a running pane to another session, and a pty-host supervisor can outlive its server. | `confirmedStopped: true` is accepted only when that observation is impossible (for example the session cannot be listed, the pane is absent from it, or fresh status fails) and the operator has confirmed the stop. The behavior attempts the observation first even when the flag is supplied, and refuses a worker it observes running. |

Malformed responses, transport failures, responses retaining resources and
legacy uncertain launches have no basis; explicit rollback or restart supersedes
them. Discard never stops work, undoes source or Git changes, resends, respawns
or closes a pane.

### Rollback persistence

Rollback records intent before changing Agenda, state or assignments. It archives
prior state, failures, partial imports and assignments and fences old evidence
with a new `rollbackId`, even at the same phase. Evidence before the selected
step and its prerequisites are retained; downstream decisions are invalidated.
Plan versions increase, completed Agenda tasks reopen with descriptions
preserved, and Git changes, ownership, worktrees and branches survive.

A landed merge is not undone: rollback checks durable receipts under the Git
merge lock, and merge/close-out retries reuse them. Earlier-step rollback starts
new review/authorization for subsequent changes. Superseding an assignment does
not stop its processes. Recovery is durable under `recovery`, historical
`recovery-<id>` and `agent-task-<id>` resources; a new explicit rollback may
supersede pending intent while retaining it in history. The skill and blocker
reference own commands and reconciliation procedures.

The reusable behavior saves a versioned launch ID and server incarnation before spawning. A launching resume uses `yinz agent launch-status SAVED_ID --json`; it never issues another spawn. Pending, unknown, mismatched and closed receipts remain blocked. Definitive version-two launch receipts with completed cleanup support deliberate discard even when Git resources remain. Legacy ID-less launches remain uncertain.

## Structured evidence and operator inputs

Inputs are JSON objects for the selected command; the launcher maps its decision
flags into them (`--handoff` to `handoffId`, `--request` to the command's request
field, `--repair`/`--ignore`/`--ignore-remaining`, `--auto-repair`/`--no-auto-repair`,
`--decision`). A flag that
conflicts with the same key in `--input-file` is rejected. Worker outputs are
supplied by pane roles. Commit identifiers are full issue-worktree Git IDs, never
branch names or abbreviations.

| Contract | Fields |
| --- | --- |
| Legacy triage result | `classification`: `bug`, `feature`, `maintenance` or `security`; `summary`: investigation and acceptance criteria. |
| Plan draft | `summary` gives the desired outcome. `constraints` lists required limits and can be empty. `steps` contains at least one short `description` with a unique `id` per step. |
| Plan correctness pass | `planVersion` identifies the draft. `revisedPlan` contains the same three fields, pre-filled. `checks` contains focused commands covering the final steps. `findings` contains only remaining blockers with unique `id`, `severity` (medium, high or critical), `description`, `requirement`, `mechanism` and nonempty source `evidence`. Reviewers cannot supply `resolution`. |
| `start` | Optional `agent` override; launcher flag `--new-worktree` creates or adopts the canonical issue worktree. |
| `adopt` | `request` (from `--request`); `plan` as a detailed record of delivered work (`summary`, `steps` with `files`, `testingStrategy`, `checks` and optional `assumptions`); `title` and `note` for the new Agenda issue, or launcher flag `--item` for an existing one; optional `agent` as for `start` and `focusedChecks: true`. The `agent` also replaces an existing issue's selection when `adopt` continues with drive, but not with `--no-drive`. Launcher flag `--worktree` selects the worktree (default: the current one). |
| `adjudicate-plan` | `handoffId` of the current `authorize_plan_revision` or `approve_plan` handoff (plan version and review fingerprint are derived from it); nonempty `dispositions`: `findingId`, `disposition` (`resolved`, `rejected`, `downgraded`), `rationale`, nonempty `evidence`; lower corrected `severity` required only for downgrade. |
| `approve` | `handoffId` of the current `approve_plan` handoff (plan version derived); `request`: actual user authorization and scope. To approve despite findings, `ignore` (plan finding IDs, from `--ignore review_plan/<id>`) and/or `ignoreRemaining` (every unresolved blocking finding) at the current `approve_plan` or `authorize_plan_revision` handoff; see [User-directed plan approval](#user-directed-plan-approval). |
| `drive` | Optional `agent` and `control`; legacy `revisionApproval: {handoffId, request}` from `--handoff` with `--request` authorizes one targeted revision; `autoRepair: {request}` from `--auto-repair --request` records a standing instruction to repair blocking review findings, and `autoRepair: {withdraw: true}` from `--no-auto-repair` withdraws it. |
| `implement` | Normally run by `drive`. Explicitly, a deliberately selected absolute `worktree` and existing feature `branch`; omitted values default to the recorded worker worktree and its branch. |
| Implementation result | `summary`; full `commit` of clean issue worktree. |
| Code review result | `planVersion`, `commit`, `steps` covering plan step IDs with `implemented` or `deviated` status; deviations require `justification`; `findings`; optional advisory `preliminaryChecks`. The controller stamps `scope` (`{kind: "full"}` or `{kind: "delta", base, paths, findings}`) from the assignment. |
| UX review result (`review-ux`) | `planVersion`, full `commit`, `assessment: {impact: material\|no_material_impact, summary, assessedPaths, limitations}`, shared `findings`, optional advisory `preliminaryChecks`. Rationale and assessed paths are nonempty even for no material impact. |
| `decide-review` | `handoffId` of the current `address_review_findings` handoff (review fingerprint derived from its `codeReviewFingerprint`), actual user `request`, `repair` and `ignore` arrays of `{role: review_code\|review_ux, findingId}`, optional `ignoreRemaining` to ignore every other blocking (medium or higher) finding. Role qualifies IDs shared across reviews. Follow-ups may be selected for repair. |
| Repair implementation result (`implement_review_fixes`) | `summary`, full clean worktree `commit`, a response per selected finding, optional `checks` (focused argv checks with IDs no plan check uses). `scopeChanges` are rejected: broader work is reported as `unresolved`. |
| Legacy repair plan result (`plan_review_fixes`) and `approve-review-fixes` | Accepted only to drain issues saved before repair planning was retired; drive never dispatches the planner or asks for approval. |
| `verify` | No input; approved issue checks and completed repairs' checks run at the reviewed commit through `yinz-issue-verify`. |
| `ready` | `handoffId` of the current `authorize_merge` handoff (commit derived); `mergeRequest` (from `--request`): user authorization to merge, accepting remaining findings at this commit. |
| `merge` | Normally no input; explicit exception is `skipCiRequest`. |
| `repair` | Optional `reason` adds context to a freshly confirmed pre-review conflict or a recorded verification or merge failure. Otherwise supply a reason. |
| `closeout` | Invoke from the pane requesting cleanup. The launcher captures `YINZ_PANE_REF`; `resume-closeout` uses the saved reference. |
| `discard-agent` | Actual operator `request`; optional `confirmedStopped: true` only for a completed worker the behavior reports it cannot observe. |
| `accept-submission` | Current running pane task's `taskId`; `request`: actual user authorization to import its accepted evidence without waiting for the pane. |
| `summarize` | `outcomeMet: true`; `summary`: original problem, delivered outcome and limits. Needed only to correct a rolled-back outcome; drive completes a landed merge itself. |

Finding severities are `low`, `medium`, `high`, `critical`. High and critical findings and demonstrated medium defects block plan approval
unless explicitly deferred. For medium, give the trigger in `mechanism`, the
consequence in `description` and supporting `evidence`. Optional improvements are low.
Implementation review findings of medium
or higher severity require user direction; users may accept any of them for
merge. Low implementation findings are follow-ups (`FOLLOW_UP_SEVERITIES`): they
start no repair round. Empty findings mean a real review found none, never skipped
review. Each draft gets one correctness pass. Review implementation edits
according to the [repair scope](#review-rounds).
The user-requested `adopt` skips planning, plan review and implementation for
existing work, never implementation reviews, verification or merge authorization.
Requirement changes invalidate affected planning evidence through refresh;
approach changes require plan revision.

Each plan check has a unique `id` (lowercase letters, digits, `-`, `_`, at most
48 characters), `command` argv array and `covers` naming plan step IDs. Commands
run verbatim without a shell, for example
`["cargo", "x", "test", "-p", "yinz-server", "-E", "test(/^tabs::/)"]`.
Checks are focused according to `AGENTS.md`, not unfiltered full suites already
covered by the merge gate. The [check policy](../.agents/skills/issue-lifecycle/references/planning.md#check-policy)
enforces argv form and focused selection when `review_plan`, legacy `plan` or `plan_review_fixes`, or
`implement_review_fixes` (its optional `checks`) evidence is submitted and when a
controller records those methods directly. It
never runs in transitions or receipt replay, so persisted plans still verify. Reviewer preliminary checks contain `command`,
`result` (`passed`, `failed`, `skipped`) and `summary`; they are advisory for
plans with checks. Approval of the presented plan approves running its checks.

### Separate implementation reviews

Drive runs technical review followed by independent UX review even when
technical findings remain. Both reviews precede repair selection. Both visible
workers assess the same implementation, issue requirements and approved plan
within the assigned [review scope](#review-rounds). Technical review independently challenges behavior
and design assumptions, traces affected callers and lifecycle paths, and inspects
weak assertions while reporting every plan step. UX review traces affected
users/tasks through discovery, normal/repeat use, waiting, failure, cancellation
and recovery, including indirect usability effects. Both read the shared
evidence/severity standards and applicable review dimensions.

`state.uxReview` is optional historical storage, never defaulted to completion.
Status and handoffs show its impact, rationale, assessed workflows/source paths,
limitations, findings and actual advisory checks alongside technical findings,
step coverage and lifecycle verification. Empty findings and supported no-impact
assessments are valid; no UI-file change alone is not a rationale. Proposed fixes
must not be marked as resolutions of newly reported defects.

Verification preflight, `ready`, `begin_merge` and resumed unlanded integration
require both current reviews covering the same commit. Verification and integration
also require recorded user acceptance of pending findings. `ready` can record
that acceptance through explicit merge sign-off. Technical approval never
substitutes for UX. New technical evidence or a repaired commit invalidates UX
and downstream evidence. UX-only rollback retains matching technical review/head
but clears UX, verification and authorization. Ready-only rollback retains both
reviews and same-commit verification. Saved original tasks, prompts, submissions
and accepted receipts resume without duplicate reviewers.

#### Review rounds

The `address_review_findings` handoff presents the current reviews' blocking
findings together with prior repair attempts. It distinguishes persistent
defects, reopened concerns and new repair regressions and asks which to
repair or ignore. Selection authorizes an `implement_review_fixes`
worker in the existing worktree directly, with no repair plan or approval step.
The worker repairs only the selected findings from their recorded evidence and
the user's request, returns a response per finding, and may add focused argv
`checks` under the check policy. Repairs preserve the original approved plan.

The first review by each role covers the feature. On repair, review the changes
needed to resolve the selected findings or the recorded verification or merge
CI failure. Group variants with the same cause and fix. A repair request does
not extend the original requirements.

- Drive binds `scope: {kind: "delta", base, paths, findings}` into the assignment.
  The source review fingerprint, requirements generation, rollback, plan,
  approval and repair result must match. For a failed gate, `repairReviewBase`
  pins both source fingerprints and the accepted implementation receipt binds
  the new HEAD. With only an operator reason, a repair can preserve the pair
  for a pure rebase. Actual edits in that case still require full review.
  A moved local `main` alone does not widen a repair diff with
  an unchanged merge base.
- `base` is the role's reviewed commit or its clean replay. `paths` comes from
  Git's diff from that base to the repair result. `findings` lists the role's
  prior obligations. Return a `priorFindings` outcome for each. Keep the original
  trigger and consequence for a persistent defect. A delta technical review
  inherits plan-step conformance from the base review.
- New `bounded-review` assignments accept new or reopened findings only for
  regressions the repair introduced. Supply a mechanism, source or check
  evidence and a `comparison`. Its `path` must be in the repair and in
  `affectedPaths`. Compare the same trigger working at the base (`before`)
  and failing at HEAD (`after`). Include the requirement verbatim from the
  issue title or note (`issueQuote`) or describe working behavior lost since
  the feature merge base (`original`). The controller checks structure, paths
  and quotations. Reviewers must establish causation.
- The controller stamps the assigned scope on the review. Missing evidence,
  a changed plan or requirements, or a rollback to `review_code` or
  `review_ux` calls for full review. Use those rollback steps for an explicit
  re-audit. Saved assignments keep their original scope rules and schema.

**Rebases.** A clean rebase alone preserves completed reviews. Outside the
locked merge, Git replays every commit from the recorded merge base through
the reviewed head onto the new base and compares the resulting trees to the
actual branch. A commit can be skipped only if applying it leaves the tree
unchanged. An earlier cherry-pick on `main` may since have been reverted.

If the trees match through HEAD, `reviewReplay` records the proof. Reviews
retain the commits the workers inspected. When a rebase separates technical
and UX review, later rebases must prove both sources reach the same base,
commit and tree. The second proof is stored in `reviewReplay.ux`. Drive runs
verification again and requires merge authorization for the new HEAD.
If a repair adds commits after a clean prefix, both roles review just those
edits. A clean rebase after technical review of the repair preserves the
pending UX delta and its prior findings. This excludes upstream changes.
Conflict resolution needs fresh technical and UX reviews. If the replay cannot
be established (for example, missing objects or rewritten edits), drive cannot
carry approval. Inspect a stale checkout or use full review for the repair.
The normal locked merge still rebases and runs its selected gate in one attempt.

After a UX repair, a delta code review checks the repair diff for technical
regressions before the delta UX review verifies the UX findings. The UX delta's
base is the last UX-reviewed commit, so it covers any intervening code repairs.

Optional `reviewDecisions` retains selections, actual requests, source reviews,
legacy repair plans and approvals, and committed results. Decisions bind
requirements, rollback, plan and the exact current reviews through
`codeReviewFingerprint`. Saved code-only repair selections still run and
prior code-only ignores still apply after UX review. New decisions record
their planning `generation` and `rollbackId`. Stale handoffs, reused IDs with
different input and unknown/duplicate finding references are rejected. Ignored
findings keep their original severity and unresolved status. In a delta
re-review, a finding the user ignored earlier in the same generation and
rollback carries that ignore forward when the reviewer reports it as `persists`,
without `reopening` and at no higher severity; a full review asks again.
Unselected findings remain pending. Merge sign-off can accept all remaining
findings; when checks have not run, record that acceptance with `decide-review`,
run checks, then record `ready` using the already-given merge request.
Acceptance never waives verification or the separate full merge CI gate.
Completed repairs' checks are added to original checks with unique lifecycle log
IDs (`<decision id>-<n>`); a legacy repair plan's checks count only when that
plan was approved. No additional approval is needed to resume the same saved
worker assignment. Explicit repair-worker restart preserves selected scope while
fencing the old worker. Ordinary rollback requires renewed decisions for
retained findings.

#### Follow-ups

Unresolved low findings are recorded in `state.reviewFollowUps` (finding
identity, latest reported form, commit, issue digest) when their review is
imported. They are excluded from blocking acceptance and from later reviewers'
prior-finding obligations, and listed in the `address_review_findings` and
`authorize_merge` handoffs, in `summarize` after an outcome rollback, and with
their Agenda item IDs in the handoffs after completion, which also show the
recorded outcome. The user can still select one with
`--repair`. A later report at medium or higher makes it blocking again. Before
completing the Agenda issue, completion (automatic in `drive` after a merge, or
`summarize`) files each remaining follow-up of the
current requirements as its own Agenda item. It records `agendaItem: {marker,
status: "creating"}` first, searches for the marker on retry before adding, and
stores the created item's ID. It ensures a symmetric Agenda `related` link
between the issue and follow-up before completion. A retry with a saved ID
checks the existing link before adding it. If Agenda confirms the saved item was
purged, completion searches by its original marker and saves the recovered or
replacement ID. Completion checks the issue title, note and eligibility before
filing follow-ups and again before marking the issue done.
A failed add or link leaves the issue `merged` for the next completion attempt.

#### Automatic completion

When a merge lands, `drive` completes the issue without a handoff. It
revalidates the Git receipt, records `outcomeMet: true` with a summary citing the
merged commit, CI gate, approved plan and code review coverage, files
follow-ups, marks the Agenda item done and returns completion. Drive compares
Agenda requirements before dispatch, so changed requirements block instead of
completing. Agenda must confirm completion of exactly the requested item and
report an empty `completion.created_items` list. If the receipt includes
`completion.created`, the count must be zero. The lifecycle then reads the task
again to verify its eligibility, completed state and unchanged requirements.
An explicit rollback to `summarize` (or to `merge` after it landed)
sets `outcomeRollback`; drive then returns `summarize` for a corrected outcome
instead of recording one. A rollback saved before this marker existed is
recognized by its recovery record targeting the merged state. Restarting an
earlier step clears the marker with the receipt. If completion stops after
Agenda accepted the item but before `done` was saved, rerunning `drive` finishes
it: a merged issue may already be completed in Agenda.

#### Auto-repair

`drive --auto-repair --request TEXT` saves the user's standing instruction in
`driver.autoRepair`. Before plan approval, the request stays pending
(`planVersion: 0`) through draft revisions. Plan approval still requires the
user's explicit decision. Approval binds the request to that plan even with
`--no-drive`. A request made after approval binds to the current approved plan.
Replacing that plan, refreshing requirements (even if later restored) or
rolling back requires a new request. A legacy pending request without a
planning generation can bind only to version 1 in the initial generation.
For later versions, renew the request even if earlier plans were drafts.
Legacy requests already bound to a plan keep their original scope.
New requests save `maxRounds: 3`. Requests without `maxRounds`, including
pending requests, retain their original two-round limit. After two rounds
the user must explicitly renew the instruction to allow a third automatic
round. An ordinary `drive` cannot extend an existing authorization.

With this instruction, drive records `decide_review` for all pending blocking
findings with the saved request and `source: "auto_repair"`. It hands back
at the authorized limit per plan and rollback, or earlier if the scope
changes, a finding reopens or the worker disputed or left a persistent finding
unresolved. Present the remaining risks and previous attempts to the user.
Never reuse the standing request as a new manual decision. The user can
explicitly select further repairs without a round limit.

The count is saved with the decision and derived from earlier decisions on
legacy issues. Restarting a worker, renewing the instruction or withdrawing
it with `drive --no-auto-repair` preserves the count.

Existing records need no bulk rewrite. Already-landed receipts remain
authoritative; integration first reconciles durable landed receipts, and landed
merges and merge/close-out rollback/replay do not require retrospective review or
fabricated evidence. Older review states are under [Legacy states](#legacy-states);
see [recovery](../.agents/skills/issue-lifecycle/references/recovery.md).

The [bounded reviewer evaluation](../.agents/skills/issue-lifecycle/references/review-evaluation.md)
records actual planted-defect and no-impact outcomes separately from lifecycle
approval. Prompt assertions test the assignment contract, not review quality.

## Reusable Swamp extension

[`extensions/yinz-agents.yaml`](../extensions/yinz-agents.yaml) packages the
`@yinz/agent` behavior and `yinz-agent-task` workflow independently of Agenda or
this issue lifecycle. The behavior methods include `run {prompt}`, `resume {}`, `status {}` and
`continue {id, prompt}`. Completion here means a correlated provider turn ended
with no background work; presentation text is optional. Only the lifecycle can
classify accepted evidence as a completed lifecycle task. Global arguments are `session`, `kind`, absolute `cwd`, and the
optional model, effort, permission and timeout settings described above. Omitted
or empty optional model, effort and permission strings preserve provider
defaults. Standalone behavior callers may optionally pass
`control: {session, paneId}` to use the same tab resolution; lifecycle workers
require it. Optional `paneMetadata` maps keys to JSON values within the
[pane limits](PLUGIN_SDK.md#pane-metadata); keys cannot be empty, contain `=` or
NUL, or start with `-`, and keys and strings must be well-formed Unicode (no
unpaired surrogates). Invalid maps fail validation before any launch intent
is saved. Each entry is sent as `agent spawn --metadata KEY=JSON`, sorted by
key. With entries, a server whose `launch-support` lacks `pane-metadata` is
refused before the launch intent is saved.
A behavior represents one original task; use a new behavior name for a new task.
`continue` is for a retained conversation, including a submission-only supplement.
Its ID and prompt are durable before delivery; identical calls retrieve that
continuation rather than sending again. Original configuration, prompt and digest
remain bound, and previous terminal turn snapshots are retained. Repeating `run` is refused, even with the same prompt. After
submission, `resume` observes its saved ID rather than sending again. It can
observe the exact saved launch before submission. A verified matching started
receipt continues that original task; definitive terminal non-execution/exit
receipts are saved as `launch_rejected`. Resume explains deliberate lifecycle
controls for those original assignments. Unknown and legacy launching tasks
remain blocked. Launch receipts do not replace task/prompt/approval,
conversation, submission, or evidence-import guards.

Prompts of at most 1 MiB in UTF-8 bytes are delivered directly. Larger prompts
are published in full under the canonical worker worktree's ignored
`.yinz-agent-prompts/` directory before a submission intent is saved or sent.
The directory is private (`0700`); artifacts are read-only (`0400`), named by
the SHA-256 of the submission ID and of the actual prompt bytes. Publication
uses a synced temporary file and an atomic, non-overwriting hard link. Existing
files must match the exact bytes and permissions; symlinks, unsafe directories
and collisions fail closed. `state.promptArtifact` records the path, submission
ID and actual prompt digest. The short guarded instruction tells the worker to
read the whole artifact and verify its SHA-256 before following it. Saved full
prompts, original task digests, evidence correlation and turn history remain
unchanged; continuation artifacts use their own turn's digest.

This transport supports local Unix workers with access to the same worktree
filesystem and hard-link support. It does not transfer artifacts to remote hosts
or grant access through worker sandboxes. Custom remote runners must reject this
delivery or inject a publisher with actual worker access. Files are immutable by
publisher convention and read-only permissions, not protected against an owner
or administrator deliberately changing permissions or replacing files. Worker
digest verification is required. Artifacts are retained without automatic
garbage collection, including artifacts left by a crash before saving intent;
keep them with the submission history. The behavior needs read/write access to
the worker worktree, even when Swamp's canonical store is elsewhere.

Resuming a saved submission always observes its original ID, including legacy
oversized submissions without artifacts and lost delivery acknowledgements. It
never changes the saved prompt, republishes an artifact or resends uncertain
work. An unavailable original submission therefore still needs deliberate
supported lifecycle recovery before a replacement assignment.

To load a tested feature branch's sources without relocating the canonical
store, set `SWAMP_BEHAVIORS_DIR` to that worktree's absolute
`extensions/behaviors` directory on the controller's subsequent Swamp invocations
and keep `--repo-dir` pointing at the canonical store. Retain that worktree and
its private artifacts while submissions may need them. This source selection
does not itself resume, replace or submit any task.

The workflow input shape is:

```json
{
  "agentName": "review-example-1",
  "agent": {
    "session": "your-running-session",
    "kind": "claude",
    "cwd": "/absolute/path/to/existing-worktree"
  },
  "prompt": "Review committed changes against local main. Do not edit. Report findings."
}
```

Installed commands are `swamp workflow validate yinz-agent-task`,
`swamp workflow run yinz-agent-task --stdin`, and `swamp behavior run <agentName>
resume|status`, all with `--repo-dir <control>`; machine reads use `--json`.
`result` is published only for a correlated completed provider turn with no
background work; final presentation text is optional. `state` retains launch, pane, conversation and
submission identity; `observation` stores live status separately. Completion is
an answer, not correctness evidence replacing lifecycle review/verification.

## Resource scheduling

From the issue worktree, run expensive builds, tests, lint and benchmarks
through the **canonical control checkout's** wrapper, including for branches
that predate the wrapper.

```sh
"$control/scripts/issue-lifecycle-resource" -- cargo x test -p yinz-server
```

Keep the original argv in plan and repair checks. Verification schedules each
baseline and approved check separately. The execution timeout starts after
admission. Leave inspection, Git, evidence submission and conversations outside
the wrapper. Ordinary Cargo commands bypass scheduling. Nested wrappers reuse
the outer reservation. Guarded legacy bootstrap keeps its own execution path.
Workers whose sandbox cannot run the wrapper or write its lock files run the
command directly.

Participating worktrees share three development slots per user. A new merge
attempt first checks for rebase conflicts under the repository merge lock.
A confirmed conflict stops the attempt before it reserves any slots.
Otherwise, a merge running a gate registers intent, closes two slots
to new development work and waits up to 30 minutes for their current commands
to finish. After that it logs a `timeout` event naming the busy locks and, on
Linux, the processes holding them, then runs the gate beside those commands.
It holds the slots it has for one full CI run or the entire ordered focused gate. The
third slot stays available throughout. A waiver skips slots and CI. The probe
still runs when enabled. If you cancel during the probe or slot wait, run
`merge` again to continue the same attempt. Once the rebase starts, cancelling
fails the attempt.
Lock files in `/tmp/yinz-lifecycle-resources-<uid>/` are permanent. The directory must be
owned by the user with mode 0700 and its regular files with mode 0600.
Slots are released when the command finishes, even if it leaves a daemon running.
If the supervisor is force-killed, its surviving command keeps the slot.
For a long wait, run `fuser -v /tmp/yinz-lifecycle-resources-$(id -u)/*.lock`.
It lists every process with a lock file open: holders, waiting `python3`
supervisors and leftover daemons, which hold nothing. On Linux, a holder has a
`lock:` line for that file in `/proc/<pid>/fdinfo/`. `lslocks` can show only
an exited supervisor. Never unlink the files to clear a queue.

On Linux, transient user scopes share sibling slices under `yinzlifecycle.slice`.
The development slice has weight 250 and the merge slice 1000, independently
for each delegated CPU and I/O controller. Idle capacity remains usable.
Settings last only at runtime. Inspect `systemctl --user status yinzlifecycle.slice`
and the user manager's `cgroup.controllers` if a weight is missing. Without a
user bus, systemd tools or delegated controllers, including in many sandboxes
and on macOS, cooperative admission still works. Setup failure never retries
the command.

Look for `lifecycle-resources` JSON on stderr or in the Swamp check and merge
logs. A `waiting` event indicates contention, and `timeout` a merge that stopped
waiting for a slot. The `start` and `finish` events
show the class, admission wait in `admissionMs`, mode, effective weights and
fallback reason. The finish event adds `executionMs`. Raw gate output files
and receipt schemas stay unchanged. Set `YINZ_LIFECYCLE_RESOURCES=off` in
the invoking environment to disable admission and weights for that process
tree. To apply it to a waiting merge, cancel that merge and run it again.
Merge authorization, verification, locking, CI and isolated targets still apply.

The limits are experimental. Compare the next 30–50 full gates with the
historical baseline before tuning. Track development waits and completed
lifecycles per day alongside these measures. The baseline alone does not
identify which failures came from contention.

| Measure | Baseline | Target |
| --- | ---: | ---: |
| Median full CI execution | 17.7 min | <16 min |
| Unsuccessful full CI runs | 39.8% | <15% |
| Median authorization to merge, including retries | 142 min | <75 min |

## Pre-review conflict check

In `implementing`, `drive` first resumes any pending task. Before launching a
fresh `review_code` worker it checks the clean issue HEAD against local `main`.
This happens after implementation, adoption, rollback to technical review and
completed review repairs. Each eligible pass reads the live policy and runs
one enabled probe. Resuming a dispatched review and starting UX review skip
this step.

A confirmed conflict returns `blocked` before either review or any checks.
The reason names both full commits, then up to 20 distinct paths from the
first conflicting commit and the number omitted, if any. Each path is a JSON
string. Decode JSON escapes (including `\u003b` for a semicolon) to recover
the Git helper's display name. Unusual names retain the [escaped byte
representation](#merge-gate-evidence). This stop creates no verification
record and `drive` never starts a repair on its own.

- Run `scripts/issue-lifecycle --item <id> repair` without input. It probes
  again, even with an optional `reason`. A confirmed conflict goes into
  `lastFailure` with both current hashes, paths, any operator context and a
  unique request ID. The implementation worker may rebase onto local `main`
  and must resolve conflicts deliberately. If it returns the same commit and
  the conflict persists, another explicit repair requests a new worker.
- If the conflict cleared, run `drive`. Without a confirmed conflict or recorded
  failure, `repair` requires a reason. A clean or disabled probe allows review.
  An unavailable probe logs its reason and also allows review. Correct invalid
  control settings before retrying. Cancellation interrupts the operation.
- If the checkout changes during the check, inspect the issue worktree, restore
  the intended clean branch and commit, then run `drive`. A replacement commit
  needs its own check when eligible. For amended adopted work, roll back to
  `review_code` first. Movement of `main` alone does not trigger a retry.

[Verification](#deterministic-verification) probes independently after both
reviews. A later conflict fails that run even when all checks pass.
[Integration](#parallel-development-and-serialized-integration) still checks
under the merge lock and requires separate merge authorization.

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

### Measure the late-conflict rate

State the observation window, time zone and issue population. Select saved
`verify` events by event time and deduplicate by workspace, issue and
`state.verification.id`. Count each rerun with a new ID once, including passes.
Later events can repeat the same verification snapshot. Exclude those copies.

For each gate (full and focused, using `verification.focusedChecks`), report
**runs with `verification.rebaseProbe.status` equal to `conflicts` divided by
all verification runs**. Give the numerator, denominator and rate. Report
disabled, unavailable and missing probe evidence separately, keeping those
runs in the denominator. Only classify an absent probe as disabled when the
policy at that time is known. Report gaps in retained history and missing
review baselines. Count early blocked handoffs and queued-merge conflicts
separately. The 31 conflicts among 46 failed verifications in #1320 exclude
passes and cannot establish this rate.

For each late conflict compare `verification.commit` and
`verification.rebaseProbe.main` to `codeReview.baseline.head` and
`codeReview.baseline.main` in that same event. Matching pairs show a conflict
already present at review start. With the same head and a changed `main`,
compare a replay against the captured review base before attributing onset
to later changes. A clean replay there establishes later onset. Leave missing,
unmatched or inconclusive comparisons unclassified and report their count.

## Deterministic verification

After current technical code review, separate UX review and user findings
decisions, `drive` (or explicit `verify`) runs, outside the repository merge lock:

1. the rebase-conflict probe (unless `rebaseProbe` is false): a read-only
   replay of the reviewed branch onto local `main` that matches `git rebase`.
   It skips branch commits whose patch is already on `main`, then replays the
   rest one by one with `git merge-tree --write-tree --merge-base` (Git 2.40+).
   The intermediate commits exist only as unreachable objects. The result is
   `clean`, `conflicts` with the first conflicting commit's paths, or
   `unavailable` with a reason, for example when the branch contains a merge
   commit;
2. the configured baseline checks, in order, for the default gate (see
   [worker defaults](#worker-defaults-and-issue-overrides));
3. the approved plan's checks, then completed repairs' checks, in order.

A configuration error stops verification before anything runs. Before each check,
the Git helper requires a clean issue branch at the reviewed commit with its own
real `target/`. Each check records exit code, duration and output. Verification
passes only when every baseline and plan check passes and the probe found no
conflicts. An unavailable probe lets verification proceed. Since `main` can
move after verification, [integration](#parallel-development-and-serialized-integration)
checks again under the lock. The actual rebase remains authoritative.

Baseline checks run at the un-rebased reviewed commit. Full merge CI runs
the same phases after rebasing. A baseline failure can therefore come from the
branch's older base, for example a new stable Clippy lint already fixed on
`main`. It still fails verification; drive's blocked reason says that the cause
may be the stale base, and the repaired implementation worker may rebase onto
local `main` when `main` already fixes it, instead of re-fixing `main`'s lines.

A check that dirties the worktree, changes branch/HEAD or is refused by the helper
fails with a reason; later checks are not run because they would test a different
tree. Other failures do not prevent later checks. After each check the helper
kills remaining processes in its process group so background children cannot
hold logs open. At one hour, a running check and its group are stopped and the
check fails as timed out with no exit code; later checks still run.

`verification` binds the run to plan version, branch and commit, with optional
`baseline` results and `rebaseProbe` (older runs have neither). Output resources
are `check-log-<verification id>-<check id>` for plan checks and
`baseline-log-<verification id>-<check id>` for baseline checks, of type
`check-log`, retrievable with
`swamp data query 'modelName == "<issue behavior>" && name == "check-log-<id>-<check>"'
--select content --repo-dir <control>`. The checklist supplies the actual query,
including any hashed behavior identity.

`ready` requires passing verification of the reviewed commit and current plan.
New plan, worktree adoption, technical or UX review, repair, refresh or rollback to
`review_ux` or earlier discards verification. Rollback of only `ready` retains
verification for an unchanged commit. Failed runs block and are not automatically
rerun by `drive`, and drive never runs `repair` itself. `repair` with no reason
copies the recorded failure items (probe conflicts, failed baseline and plan
checks with their log names) into `lastFailure`. The controller copies the failed
checks' logs into the private assignment directory so the worker can read them
without querying Swamp or accessing the control checkout. The implementation
worker may rebase onto local `main` for probe conflicts, a failed baseline check
already fixed on local `main`, or an explicit operator request for that rebase
in the repair reason. Environment-only explicit reruns and repair procedures are in
the recovery reference. Every run remains in event history. The launcher prints
the checklist (probe line, baseline lines, plan lines) on stderr and JSON on
stdout, exiting 2 on failure.

The correctness pass must supply checks. Empty or cancelled checks cannot pass.
Older approved plans without `checks` are described under [Legacy states](#legacy-states).

## Development checks and the merge gate

Development uses targeted tests covering changed behavior and affected callers,
with the command, result and coverage rationale recorded. Failures and flakes
are defects fixed in the current branch; a passing rerun alone does not resolve
them. Each worktree has its own real `target/`: no `CARGO_TARGET_DIR`, changed
`build.target-dir`, shared build directory, shared targets, symlinked targets,
hardlinked mutable artifacts or copying mutable build artifacts/binaries/metadata
between worktrees. A `CARGO_BUILD_BUILD_DIR` or `build.build-dir` value must resolve
inside the worktree, such as `{workspace-root}/target/build`, or contain
`{workspace-path-hash}`. The worktree's own binary is built before tests that use it.

The default merge gate is `cargo x ci check` after rebase onto current local `main`:
format checking, lint, tests and integration tests. Docker suites are separate;
relevant remote tests accompany changed remote behavior. Only an explicit user
request for that merge permits `skipCiRequest`, recording request and scope.
Prior passes, a small diff, expensive builds, time pressure and agent judgment
are not waivers. Skipped CI is recorded as skipped, never passed.

To opt in to focused checks for an issue, pass `{"focusedChecks": true}` with
`approve --handoff <id> --request '<user approval and rationale>' --input-file <file>`.
Verification runs the approved ordered checks, including completed repair checks,
at the reviewed commit and omits configured baselines. The separate `ready`
decision still authorizes that commit. Integration reruns the same checks after
rebase under the shared merge lock and fast-forwards only if they pass. The
focused gate cannot be combined with a CI waiver or the pinned bootstrap.

### Check command rules

Checks are validated when evidence (`review_plan`, legacy `plan` or `plan_review_fixes`,
or the optional `checks` of an `implement_review_fixes` result) is
submitted; a violation is rejected and listed in full, and the worker corrects
the submission in place. Persisted plans are not re-validated. Each check's
`command` is an argv array run directly in the issue worktree without a shell:

- Put every argument in its own element. Shell operators (`&&`, `||`, `|`, `;`,
  `&`, redirections), `sh`/`bash -c` wrappers, `$VARIABLES` and `~` paths are
  rejected because nothing is expanded.
- Set environment variables only through a leading `env NAME=VALUE`. Never set
  `CARGO_TARGET_DIR`, `--target-dir`, or a target-dir or build-dir config. A
  `CARGO_TARGET_DIR=`, `CARGO_BUILD_TARGET_DIR=` or `CARGO_BUILD_BUILD_DIR=`
  assignment is rejected wherever it appears in argv, including behind any
  runner or in an `env -S` string, which is split with GNU env's quoting and
  `\_` separators. Any element containing such an assignment is rejected, even
  a `grep` pattern; search for `CARGO_TARGET_DIR` without the `=`. Use only
  env's `-i`, `-0`, `-v`, `-u`, `-C`, `-S` and `-a` options (and their long
  forms); other env options and `--env0-from`, whose entries cannot be
  inspected, are rejected.
- `cargo x test`, `cargo test` and `cargo nextest run` need a package (`-p`) or a
  test selection (`-E` filterset, a test name, or a named `--test`, `--bench`,
  `--bin` or `--example` target); `--workspace` (or a package glob such as
  `-p '*'` or `-p 'yinz-*'`) does not count, and neither does an empty name,
  `-E 'all()'`, `-E 'not none()'` or a `--skip` pattern.
  The values of nextest options such as `--no-tests`, `--build-jobs` or
  `--config-file` are not test names. `cargo x test` and
  `cargo x integration-test` pass everything after `--` to nextest as nextest
  options, so `cargo x test -- --run-ignored all` is unfiltered and
  `cargo x integration-test -- -E 'test(x)' -j 16` is bounded. With an explicit
  `--`, put every nextest option after it (`cargo x test -- -p a -- --exact
  name`): xtask rejects flags it does not own before the `--`.
- `cargo x integration-test` needs a selection and `-j N` (or `--serial`).
- `cargo x format` needs `--check`; `cargo x lint` must not use `--fix`;
  `cargo x build` is allowed. `cargo x ci` is the merge gate the lifecycle runs
  at merge. `cargo x run` (and the `cargo q` alias) launches the interactive app,
  and a check must terminate. Other `cargo x` subcommands are not development
  checks.
- The xtask rules also apply to `cargo run` of the xtask package, however it is
  named (`-p xtask`, `-p=xtask`, `xtask@0.1.0` or another package spec,
  `--bin xtask`, `-m`/`--manifest-path xtask/Cargo.toml`, or a working directory
  inside `xtask/`), to the xtask binary itself (`target/debug/xtask`), and to
  the repository's cargo aliases in `.cargo/config.toml` (`xtask`, `x`, `q`,
  `make`); the nextest rules apply to the `cargo-nextest` binary. Checks must not define cargo aliases
  (`--config alias.…`, `CARGO_ALIAS_…=`) or pass `--config` files.
- Use nextest's `--no-capture` and `-j N`, never libtest's `--nocapture` or
  `--test-threads`.
- Wrappers do not exempt a command: the cargo rules apply behind `env`
  (including `-C`, `-S` and `-a`), `timeout`, `nice`, `ionice`, `time`,
  `stdbuf`, `nohup`, and to every `cargo` that appears later in the argv.

### Merge-gate evidence

Each attempt retains evidence in the shared Git directory:

| Path | Contents |
| --- | --- |
| `yinz-lifecycle/merges/<attemptId>.json` | Receipt with status, commits, CI result and failure. |
| `yinz-lifecycle/merges/<attemptId>/ci-check.log` | Complete CI stdout/stderr, surviving terminal and Swamp output. |
| `yinz-lifecycle/merges/<attemptId>/focused-check-<n>.log` | Output of the nth approved check at the receipt's rebased commit. |

For a conflict detected before rebase, read the receipt's `failure` or the
blocked handoff's attempt summary. There is no gate log. The message names
both full commit IDs and lists up to 100 distinct paths from the first
conflicting commit, followed by the number of additional distinct paths omitted.
Ordinary paths appear in double quotes. Names with control characters, invalid
UTF-8, leading or trailing whitespace, quotes or backslashes appear as Python
bytes literals, such as `b'one\ntwo'` for a name containing a newline.

Focused receipts record the approval request, reviewed verification ID, ordered
commands and outcomes with their exit codes and log paths.

Output streams to the terminal and Swamp `merge-log-<attemptId>`. CI emits
`>> ci phase <name>: passed|failed`. Receipt `ci` records `log`, `exitCode`, only
reported `phases` (missing markers never mean passed), `failedTests` (nextest
failure/timeout/signal lines and failed doctests, at most 50),
`failedTestsTruncated` for the rest, and one-line `summary`. Interruption keeps
partial logs with null exit code.

Each new receipt's `previousAttempts` lists the issue's earlier failed attempts.
A failed test that also failed in recent earlier attempts (any issue) is listed in
optional `ci.recurringTests` and named in the summary suffix
`recurring: <test> (also failed in N earlier attempts: ...)`.
State `mergeFailures` survives repair, rollback and eventual merge, exposing the
failed-then-passed sequence. A later pass cannot hide a flake. Failure output and
blocked presentation include the summary and attempt history, plus any phases,
failed tests and log. `repair` appends the summary and any log to `lastFailure`
for the next implementation worker, with or without a reason. Retrying does
not overwrite evidence.

### Legacy scoped merge bootstrap

The controller can use the private bootstrap adapter for one reviewed legacy
landing under a recorded scoped waiver and separate merge sign-off. The
qualification covers Linux x86-64, Linux 5.8 or later, Git 2.43.0 with files
refs, Python 3.12 and local ext4 storage that honors flushes. Both Git
checkouts and the common Git directory must use the same ext4 device. The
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

## Typed evidence submissions

The controller saves the exact task and opens an `issue-evidence-<task UUID>`
Swamp behavior in the canonical control checkout before launching its worker.
The immutable assignment binds the task, role, worker configuration and prompt,
issue requirements generation, lifecycle snapshot and rollback identity, plan
version, and dispatched technical/UX review commit. `status` includes the task's current
submission resource, with its embedded lifecycle states replaced by `beforeDigest`
and `nextDigest`, as well as the lifecycle and provider records.

New tasks use assignment contract 3 and bind `evidencePolicy` into the
assignment digest. Brief drafts and their correctness reviews use `brief-plan`.
Other tasks use `medium-defects`. Submission and receipt replay use the same policy.
Older assignments keep their original review evidence and revision response
requirements, including while a worker is still running.

Before sending a prompt, the controller publishes the assignment in a private
directory (mode `0700`, files `0400`) and binds its manifest into the prompt.
The usual location is `<git-common-dir>/yinz-lifecycle/assignments/<task UUID>/`.
New AGY assignments use `<system temporary directory>/<task UUID>/` so the
sandbox can read them without access to the Git directory or another checkout.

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

Publication is idempotent and refuses files that differ from the manifest; a
missing file is regenerated only when it reproduces byte for byte. The directories
are retained until removed, including by system temporary file cleanup.
The worker fills the template and runs the exact helper path in the prompt.
For AGY, use `$ASSIGNMENT_DIR/submit_evidence.py`. Other workers use the usual
control checkout path.

```sh
python3 -I "$CONTROL_REPO/scripts/issue_lifecycle/submit_evidence.py" \
  --task-dir "$ASSIGNMENT_DIR" --assignment-digest "$DIGEST" evidence.json
```

The helper takes the behavior and control directory only from `target.json`,
checks every file against the manifest and the digest before sending, fills
`taskId`, `assignmentDigest` and `role`, submits, then queries the submission. It
exits 0 only for this task's accepted receipt (printing it), 1 for a rejection,
supersession or error (printing the validation message), and 2 when it refused
before sending. `--status` reports acceptance without submitting (0 accepted,
3 open), for use after a lost acknowledgement; `--print-commands` prints the
underlying commands. The server fills `planVersion` and `commit` from the bound
assignment for every contract; supplied values must match.

The underlying interface is unchanged, and contract-1/2 prompts still name it:
the worker writes a temporary JSON submission file with `taskId`,
`assignmentDigest`, `role` and `evidence`, then runs:

```sh
swamp behavior run "$EVIDENCE_BEHAVIOR" submit \
  --repo-dir "$CONTROL_REPO" --stdin --literal-inputs --json < "$SUBMISSION_FILE"
swamp data query "behavior(\"$EVIDENCE_BEHAVIOR\") && name == \"submission\"" \
  --repo-dir "$CONTROL_REPO" --select content --single --json
```

Use the sanitized local environment in the assignment. `--literal-inputs` keeps
source excerpts literal. The method's strict role schema and semantic validators
run before a single accepted resource is published. Resource schema declarations
alone are insufficient: Swamp's resource writer reports mismatches as warnings.
The short submission method opts into Swamp's `rollbackOnFailure` boundary and
performs no external mutations. Its resource has infinite lifetime and preserves
the accepted evidence and receipt when superseded.

A matching `status: accepted` receipt acknowledges the original task and payload.
An identical replay acknowledges the existing acceptance without rewriting it;
the query returns its original receipt. Different evidence conflicts. Validation errors are returned while the worker is still running and
can correct its submission. If acknowledgement is lost, query this resource
before replaying. Final prose may be arbitrary, truncated or absent. A provider
turn ending without accepted evidence leaves the lifecycle task unresolved.

The controller imports the receipt only after correlated provider completion and
background-work checks, and rechecks current requirements and applicable Git
state. Acceptance and projection are separate durable facts. Import uses a stable
per-task event identity and resumes partial event/state/task writes without
repeating investigation. Later requirements or Git changes can make accepted
historical evidence inapplicable without deleting it.

Accepted evidence can still wait indefinitely on its pane, for example when the
pane keeps reporting background work that already finished. When the receipt is
accepted and the pane reports only background work for two consecutive ordinary
timeouts (`BACKGROUND_STALL_TIMEOUTS`), `drive` stops observing and returns a
`blocked` handoff. Background work counts from the child's saved state or from the
worker's agent row in the timed-out response, where Yinz reports it; the child
must be waiting on its submitted prompt or observing background work. The handoff
names the task, the implementation commit when there is one, the reported
background task IDs and the recovery command. Yinz cannot tell a foreground turn
that is still running from one that ended with background work left, so unless
the child observed the turn's answer the handoff says so and asks for the pane to
be checked first. The driver saves this as `backgroundStall` with the child
observation it rests on. Later `drive` calls present the same handoff without
observing the pane or launching another worker while that observation is the
latest. `resume-agent` still observes the pane; once it saves a newer observation,
`drive` drops the stall and continues from it, importing a completed child or
observing again. When evidence is not accepted, or the pane reports no background
work, `drive` keeps observing.

With the user's explicit authorization, `accept-submission {taskId, request}`
imports the accepted receipt without waiting:

```sh
"$LIFECYCLE_REPO/scripts/issue-lifecycle" --item "$AGENDA_ITEM_ID" \
  accept-submission --input-file /tmp/accept-submission.json
```

It requires the current running task, an accepted receipt with that task ID and
assignment digest, and current requirements and lifecycle snapshot. The task must
also have `drive`'s recorded stall, a child observing background work after its
turn's answer, or a closed pane (`target_closed`); a waiting pane may still be
running its foreground turn. For
implementation and repair roles it also requires the clean issue branch at the
evidence commit. A child that completed normally is refused; use `resume-agent`
for it. The command records the request, a reason, the observed phase and
background tasks on the task as `acceptance` before import. It then follows the
ordinary import, so lifecycle state and the driver's implementation are the same
as after normal completion. An interrupted import resumes through `drive` or
`resume-agent`. An identical retry does nothing; a different request is refused.
The pane receives no input and is not closed, and guarded cleanup is skipped.
Close it deliberately after inspection. While the task is unresolved, do not
close the pane, run `agent close-completed`, or send it prompts or steering text to
make it finish; startup dialogs and permission prompts are still answered
deliberately. A pane closed without a retained completion proof leaves the result
`target_closed`, and only accepted evidence or an explicitly requested rollback or
`restart-agent` can then resolve the task.

For a missing submission or legacy supplement, continue the original context:

```sh
"$LIFECYCLE_REPO/scripts/issue-lifecycle" --item "$AGENDA_ITEM_ID" \
  continue-agent --input-file /tmp/continue-submission.json
```

The input contains the original `taskId` and a nonempty `request` to submit the
existing findings. Identical requests reuse their saved continuation. Recovery
checks for already-accepted evidence first. Changed continuation requests can
start another submission-only turn in that same conversation. Missing, cleaned,
active or replaced conversations block; no replacement worker is launched.

Worker authority covers only its assigned `submit` method and receipt query.
Approvals, adjudication, rollback, restart, worktree preparation, merge, CI waivers
and Agenda mutations remain controller operations. Rollback and discard save their
intent and close the evidence behavior before changing parent state. Submission
and closing serialize on that behavior's lock, retaining earlier receipts.

Submission must never acquire the issue OS lock or call a waiting issue/agent
method: the controller holds those locks during provider work. Its separate
behavior lock permits immediate validation without a cycle. Current direct CLI
submission supports healthy local format-2 filesystem datastores. Preflight
rejects solo format-3 and custom backends before dispatch; format-3's command-wide
writer lease requires different orchestration or Swamp server execution before it
can support this waiting pattern. Worker sandboxes need authorized access to the
canonical submission interface; do not bypass permissions or create another store.
Swamp's optional durable-write setting adds filesystem syncing for power-loss
protection; atomic publication already covers process interruption.

## Parallel development and serialized integration

Issues may plan, develop and review independently in isolated worktrees. Swamp
serializes methods per issue. `yinz-issue-merge` uses the shared
`yinz-main-merge` coordinator, which calls the behavior's `integrate` method; an
additional OS lock protects the common Git repository. These are distinct from
per-issue locking.

The repository lock spans the fresh probe, slot wait, rebase, selected gate
and fast-forward merge. Waiting order is not FIFO. Independent Git commands
can still move `main` outside this lock.

When a queued attempt acquires the lock, it first reconciles any existing
receipt. For a new attempt, after validating the issue and checkouts, it probes
the reviewed commit against current local `main` by default. A conflict stops
the attempt with the issue branch attached and the worktree clean. Inspect the
[failed receipt](#merge-gate-evidence) and run `repair` without input to pass the
conflict to the implementation worker. Resolve conflicts deliberately when
rebasing the retained branch onto local `main`. Earlier verification stays in
event history. The repair needs fresh technical and UX reviews, verification
and merge authorization.

With a clean, disabled or unavailable probe, the attempt proceeds to the usual
slot wait and revalidation before the real rebase. That rebase can still stop
mid-conflict. Inspect the retained worktree before proceeding.

The lifecycle advances local `main` only. Fetch, push, PR creation, remote merge,
deployment and notifications to others are outside its scope and require their
own user instruction. Optional close-out can be requested after merge;
failed worktrees remain for diagnosis. Completion requires local merge and
`outcomeMet: true`; unmet issues remain open with remaining work recorded.

## Optional resource close-out

Run this from the Yinz pane where cleanup was requested:

```sh
scripts/issue-lifecycle --item 77 closeout
```

The command verifies the recorded issue commit and current issue branch tip are
in local `main`. Staged changes, unstaged edits, and non-ignored untracked files
keep the worktree and pane open. Once merged and clean, Git removes the issue
worktree (including ignored build outputs) and deletes its local branch. The
launcher captures `YINZ_PANE_REF` and passes it to `yinz action close-pane
--pane-ref <ref>` after Git cleanup. The server checks that it still owns the
referenced pane, even if another pane started the issue or has focus.

Git progress and the pane reference are saved for `resume-closeout`. If the
request lacked a pane reference, run `closeout` from the intended pane to finish.
An older partial cleanup reuses its recorded Git progress. The legacy
`--decision accept --request 'cleanup'` spelling still works. A merge by itself
leaves the worktree, branch and pane in place. Agenda completion runs through
the normal lifecycle independently of resource cleanup.

## Validation boundaries

Extension checks live under `extensions/`: `deno task check`, `deno task lint`,
`deno task fmt` and `deno task test`. Focused selection follows `AGENTS.md`;
these are available checks, not an instruction to run unfiltered suites during
development. Root Python test modules are selected separately with
`python3 -m unittest discover -s scripts/issue_lifecycle/unit -p <filename>`:

| Module | Boundary |
| --- | --- |
| `test_git_ops.py` | Local Git locking, ordering and recovery, claim-new, the rebase probe and recurring failures, with fake Cargo gates. |
| `test_resources.py` | Disposable concurrent workers, admission, cancellation, nested wrappers and systemd fallback. |
| `test_workspace.py` | Workspace configuration and identity, launcher start origin, adoption preflight and issue reuse, and verification settings. |
| `test_decisions.py` | Launcher decision flags and the drive/merge chaining rules, without Swamp. |
| `test_submit_evidence.py` | The worker submission helper's refusals, outcomes and exit codes. |
| `test_observations.py` | Status diagnostics and `taskRecovery`, including the shared discard fixture and the canonical state digest shared with the controller. |
| `test_continuity_report.py` | The read-only continuity report. |
| `test_skill_links.py` | Every relative link and anchor in the skill, its references and this guide; single-copy and wording guards. |
| `test_swamp_smoke.py` | Installed-command dispatch, Agenda and local merges in disposable repository/data fixtures; requires installed Swamp and Agenda. |

Focused tests cover transitions, role dispatch, revision authorization,
adjudication, human handoffs, timeout observation, interrupted imports, stale
evidence, restart invalidation, Agenda/Yinz adapters and prompt correlation.
Agent tests inject a Yinz runner. The installed-command smoke test checks a
single correctness revision, unresolved blocker adjudication without another
worker, separate implementation approval, original-submission timeout
resume and handoff resume without duplicate prompts. It also fails a fake Cargo
merge gate, checks receipt/log/blocked handoff/repair, then both attempts after a
passing merge.

The installed-command smoke test submits evidence from a second process while the
controller waits and drives planning through review with truncated final chat.
It also checks continuation and handoff resume without duplicate submissions,
stale finding selections, acceptance without invented resolutions, a selected
repair going straight to the repair worker with its own focused check, delta
re-reviews stamped with the reviewed base commit and the repair's changed paths,
and a full re-review after rollback.

### Live AGY lifecycle checks

Run these opt-in tests from a checkout already trusted by AGY. They use real
Gemini Helium Low turns (`gemini-helium-low`, effort `low`) and require installed,
signed-in AGY and Swamp, Agenda and Python 3.12.

```sh
cargo x build
python3.12 scripts/issue_lifecycle/unit/live_agy.py -v
```

The shorter check (`-k triage`) runs one worker through classification.
The other (`-k drive`) runs planning and plan review through the first human
approval handoff. Neither approves a plan or starts implementation.

Each check starts a private headless Yinz session with the worktree binary
and seeds a disposable issue with this checkout as the worker directory,
skipping the Git claim. The checks cover the controller pane reference, provider
model and conversation, file and command tools, typed evidence receipt,
turn acknowledgement and guarded worker closure. They install hooks in a
temporary home and reuse the AGY profile, so the conversations can appear in
AGY history. They leave live issues and installed Yinz hooks alone.

The fixture does not run the merge gate. The real full gate runs at authorized
local merge. `test_skill_links.py` checks links, anchors and a few wording guards
in the skill text.

## Persisted record size

Swamp loads each record whole and stringifies query results together, so no
record may grow with the number of review rounds. The behavior keeps each
large value once and refers to it by digest:

| Record | Holds | Instead of |
| --- | --- | --- |
| `review-diff-<sha256>` file | One decoded diff body, named by its SHA-256. | Inline `featureDiff`/`delta` in every review, history entry, decision and task continuity. |
| `snapshot-<sha256>` resource | The lifecycle state a task was dispatched against, named by its canonical digest. | `before`/`next` states inside tasks, the driver and recovery replacements. |
| `agent-task` | `beforeDigest`, `nextDigest` once importing, and the accepted receipt with `nextDigest`. | Full `before`, `next` and receipt `next` states. The evidence submission keeps the assignment's `before` once. |
| `driver` | Compact implementation and reserved revision tasks. | Embedded tasks with their states. |
| `handoff` | `stateDigest`, the `lifecycle` summary, `assignmentRef` and `implementationRef`. | The whole state and both tasks. |

Fencing compares canonical digests (sorted keys, SHA-256) where it compared whole
states. Review fingerprints hash review JSON, which once embedded diff bodies,
and identify findings (`FindingIdentity.reviewFingerprint`), decisions and
handoffs. Compaction therefore records, in `state.fingerprintAliases`, the
fingerprint each review and decision scope had with its bodies inline, keyed by
the digest of the same input with references; fingerprint readers use the
recorded value. Reviews recorded with references hash that compact form and need
no alias. The plan review fingerprint and packet digests never covered diff
bodies.

`compact` (`scripts/issue-lifecycle --item N compact`) brings an issue saved
before this layout to it. It refuses while a rollback is pending, the current
task is unresolved or a reserved assignment is pending. It reads the state, the
current task, the driver and the finished `recovery` record once each; stores
each distinct diff once; records fingerprint aliases from the full form and
refuses if any review or decision fingerprint, finding identity, follow-up,
ignore or active repair would change; replaces the old `handoff`, unread, with a
small invalidated record; then saves the compacted state and strips the states
of the task, the driver's tasks and the recovery's tasks into snapshots. The
recovery keeps its own `before`, `next` and `reconciled` states, with diffs by
reference. A task that already names its
snapshot by digest is renamed to the digest of the compacted snapshot, so every
digest fence still matches the compacted state. The task's evidence submission
is not rewritten: the evidence behavior recomputes the compacted form of the
assignment it bound, so a later rollback can still supersede the task. Reviews,
decisions, follow-ups, verification and history keep their content and meaning.
A compact issue is left untouched, so rerunning is safe. The next `drive`
presents the current handoff from the recorded evidence without rerunning
reviews.

## Legacy states

Six open issues predate current contracts. Their records parse unchanged and
finish under their saved contracts; nothing migrates them automatically or
regenerates saved prompts (`compact` is the one explicit, content-preserving
rewrite). When a handoff, status or blocker names one of these states:

| State | What to do |
| --- | --- |
| Origin without `workerWorktree` | Resume and repeated `start` do not invent an origin. Workers use the recorded implementation worktree when present, otherwise the control checkout; `prepare_worktree` asks for `implement` with an explicit `worktree` and `branch`, and legacy preparation may create or adopt a worktree. |
| Legacy explicit agent flow (no saved `workerAgent`) | `drive` needs explicit `{agent: {session, kind, model?, effort?, ...}}` provider settings. |
| Older driver without control identity | Supply `control: {session, paneId}` (with or without `agent`) before new launches; it is added without replacing provider settings. No automatic-tab fallback. |
| Task saved before worker tagging (no `config.paneMetadata`) | Its launch, recovery and resume proceed untagged with the original configuration; the next new task is tagged. |
| Unlaunched legacy task | Needs an explicit `restart-agent` with control identity and the user's request. |
| Legacy pending task without a typed submission | `continue-agent` with the user's request asks the original worker for a typed submission supplement without changing its prompt or configuration. Legacy implementation-only reports need one because their commit binding was stored only in chat. A legacy `applying` task with a saved state-changing `next` projection reconciles directly. An unavailable original conversation blocks supplementation and never launches another investigation. |
| Legacy structured rejection | A resource-free structured `launch_rejected` without a version-two receipt stays readable and discard-eligible; legacy ID-less launches remain uncertain. |
| Legacy placement and cleanup | Existing saved tasks keep their original tab placement and cleanup behavior. |
| Detailed plans and saved assignments | Plans without `constraints` keep the earlier contract. Blocking findings permit one automatic revision and review per generation. Later versions count as having used it. Only `authorize_plan_revision` with explicit direction allows another round. Resume reuses saved reservations, prompts and authorizations. Refresh with changed requirements starts a short draft. |
| Legacy plan without `checks` | Keeps the reviewer-reported gate: both current reviews are required and `ready` rejects failed preliminary checks from either reviewer. Repair checks augment it without discarding failed preliminary checks; without them the handoff states that no deterministic verification ran. A separate current UX assessment is still required. |
| Repair selected before planning was retired | Drains without a data rewrite. With no repair plan yet, or a plan awaiting `approve_review_fixes`, the next `drive` dispatches `implement_review_fixes` directly and replaces the saved handoff; until then `approve-review-fixes` against that current handoff still records approval. A running `plan_review_fixes` worker's evidence still imports and the plan becomes guidance. An unapproved plan's checks are not added to verification; an approved one's are. New planner dispatch and planner restart are refused. |
| Decisions without `generation`/`rollbackId` | Parse unchanged; their ignores apply only to the exact reviews they named and never carry forward. |
| Legacy implementing work with technical review only | Proceeds to UX review; this is not synthetic approval. |
| Legacy unmerged ready state without UX | Blocks: with the user's request, `rollback` to `review_ux`, then `drive`, checks and a new merge authorization. Legacy ready findings with both reviews return to `address_review_findings`. |
| Legacy unlanded active attempt | Needs `repair` and fresh reviews. First consult its durable receipt: a landed merge is a fact, and merge/close-out replay reuses it without inventing UX evidence. |
| Inline diffs and embedded states | Records saved before [compact records](#persisted-record-size) parse and work unchanged, but can exceed Swamp's memory limits (`status` failing with `Invalid string length`, or `drive` running out of heap). With no pending rollback or unresolved task, run `compact` once, then `drive`. |
| Review task saved before compact records but never published | Compact records changed the review roles' evidence schema, so a `review_code` or `review_ux` task saved before the upgrade can no longer regenerate a missing `evidence-schema.json` byte-for-byte. If its assignment was interrupted before publication, resume refuses with `Assignment file evidence-schema.json is missing and cannot be reproduced byte-for-byte`. Inspect the task, then, with the user's request, run `restart-agent` with control identity; the replacement worker gets the current schema. Published assignments are unaffected. |

Legacy explicit decision inputs (`approve {planVersion, request}`,
`adjudicate-plan {planVersion, reviewFingerprint, dispositions}`,
`decide-review {id, reviewFingerprint, ...}`, `ready {commit, mergeRequest}`)
keep their original binding for records and fixtures that predate handoff-bound
decisions; controllers use `--handoff`. Any explicit value supplied with a
`handoffId` must match the derived one.

## Design origin

The source is Swamp's `@swamp/issue-lifecycle` and
`.claude/skills/issue-lifecycle/SKILL.md`, with schemas in
`extensions/models/_lib/schemas.ts` and DAGs under `verification/`.
Swamp's `design/primitives/workflows.md` and `design/primitives/behaviors.md`
explain the primitive boundaries. Yinz preserves typed state methods, DAG
orchestration and agent-supplied reviewed evidence, replacing Swamp Club/GitHub
stages with Agenda identity, local verification and a local merge receipt.
It does not synthesize evidence for ad-hoc work or complete unmet outcomes.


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
elapsed time, absence, raw Stop, end_turn or EOF. Historical #78 facts already
deleted cannot be reconstructed by this path. Restart/rollback and cleanup still
require their existing controller authority; do not repeat finished work merely
to rebuild bookkeeping. See docs/AGENT_CLI.md, “Closed submission reconciliation”,
for the response fields and direct wait syntax.

### Completion recovery and inconsistent run observations

Controller recovery first checks the original child's durable completion when
its typed receipt is already accepted. It validates the same result and receipt
used by ordinary import, including assignment, conversation, submission and
commit freshness. It does not invoke the completed worker again. Interrupted
imports retain their existing event and task reconciliation guards; cleanup
remains separately retryable.

Wait failures carry an optional `failureKind` (`timeout` or `other`), and child
state records which wait produced the latest observation (`observedVia`). Only a
fresh, correlated timeout with matching available server, turn and directory
identity is eligible for automatic observation: phase `spawned`, `waiting`,
`background` (the phase itself proves the correlated completed reply), or
`submitting` when the saved reply is the same submission's acknowledged,
started delivery; the agent busy with no not-ready reason or `not_idle`,
`unresolved_turn` or `unconsumed_input`. Transport errors cannot reuse a
previous timeout's raw response. Each ordinary timeout that `drive` continues past
is logged with `task`, `role`, `rounds`, `stalledRounds`, `phase`, `agentState`,
`backgroundTasks` and `submissionAccepted`. Legacy records acquire this classification on
the next observation; elapsed time never determines worker staleness.

Drive retries are bounded per invocation: 48 wait windows for ordinary timeouts,
two re-observations of completion-unreconciled or recorded post-submission
transport errors, six retries of transient cleanup guards, and three
launch-preflight transport retries (a `preflight` child with no launch intent
has sent no spawn), all within 8 hours. Budgets live in memory; rerunning drive
starts a new one. A close-completed refusal is recorded on the child as
`cleanupRefusal` with a `retryable` flag computed from the refusal text and the
worker's structured facts; identity and correlation refusals are never retryable.
The recovery reference lists every class and the failures that stay blocked.

The launcher's read-only `status` adds `workerObservation` and `diagnostics` to
its existing JSON response. Diagnostics include reason codes, original worker
identities, exact inconsistent workflow run IDs and recovery actions. A workflow
still recorded running after its issue reaches done is an inconsistent
observation, not proof of a dead controller. Status never cancels, finalizes or
rewrites historical runs, and its observations never authorize evidence import.

`status` also adds `taskRecovery`, computed in Python from the same durable
records so it works while `drive` holds the issue lock. Its rules follow drive's
classification: the first match among pending rollback, no or resolved task,
pending discard, pending cleanup, identity diagnostics, undelivered continuation,
the bounded retry classes, discard bases, completed worker without evidence,
interruption, dialog and a final `inspect`. It names `kind`, `command`,
`requiresUserRequest`, `alternatives`, `discard` eligibility with every
condition, and `lastError`, with the placeholder `<the user's actual request>`
where a request is needed. It is advisory; every named method re-verifies its
conditions. `scripts/issue_lifecycle/unit/fixtures/discard_cases.json` keeps its
discard predicates aligned with the TypeScript ones, and
`scripts/issue_lifecycle/unit/fixtures/recovery_cases.json` keeps its recovery
classes aligned with drive's `classifyWorkerFailure`.

## Review continuity and assessment

New worker assignments use `contractVersion: 3`: contract-2 continuity plus the
assignment files and helper described under
[typed evidence submissions](#typed-evidence-submissions). Contract-2 assignments
keep their inline packet and base64 diffs. Their optional-on-disk `continuity` context is mandatory for new dispatch
and bound by the assignment digest to task ID, requirements digest/generation,
rollback identity, plan version, current role review fingerprints, packet digest
and captured full Git object IDs. Saved legacy assignments retain their original
schema, prompts and submission supplements. Strong completeness checks apply only
to new assignments; old records are never rewritten or made to reinvestigate.

Before implementation/review dispatch, the Git helper captures local main,
merge-base and reviewed HEAD, complete binary-capable feature diff, optional prior
endpoint delta, ancestry, changed-baseline flag and explicit limitations. UX pins
the technical review's endpoints even if local main moves. On divergent
history, `baseline.replay` identifies a proven clean prefix for the
[repair diff](#review-rounds). Missing prior objects disable delta and reuse
assistance. Missing required current objects block dispatch. Captured diffs
are untruncated, with explicit base64 encoding for non-UTF-8 diff bytes; the saved assignment is authoritative even if named refs move.
Each body is stored once by the SHA-256 of its decoded bytes; the baseline keeps
`featureDiffRef`/`deltaRef` (`sha256`, `bytes`, source `encoding`), and the Git
helper receives only prior commit identities. Baselines saved earlier keep inline
`featureDiff`/`delta` and are read as before.

`reviewHistory` archives superseded role reviews before ordinary implementation,
plan change, review replacement, requirements refresh and rollback clear them.
Archives retain requirements/generation, rollback, role and fingerprint. A UX-only
rollback archives only UX and retains matching technical evidence. Only the
exact pair pinned at repair can be restored after a proven clean replay. Concern identity includes issue, role, origin fingerprint
and stable finding ID. Cross-role links preserve independent obligations. New delta assignments carry `continuity.packetFormat: "delta"`. Their bound
packet contains the requirements, approved outcome, constraints, steps and
checks, outstanding role findings and evidence, applicable decisions, repair
responses, paths, endpoints and a reference to the authoritative snapshot.
Brief plans carry all steps. Detailed plans include steps selected by file and
check references. The complete snapshot and feature diff remain available on demand. The same
function generates and validates these bytes. Unmarked assignments retain their
original digests. The full packet carries complete saved planning/review decisions, user authorizations,
selected findings, legacy repair plans, repair responses, approved and repair checks and failure log
references; it distinguishes worker-proposed tradeoffs from dispositions and
actual approvals. Changed requirements retain archives as context without
importing their old obligations into the new digest.

Repair implementers respond to every selection with `addressed`, `disputed` or
`unresolved`, rationale, affected paths and source/check evidence. Work beyond the
selected findings is reported as `unresolved`; broader scope needs a plan
revision. Legacy repair planners mapped every selected full finding identity to
repair steps and checks. Implementation claims never close findings. Subsequent reviewers respond to prior unresolved findings with
`persists`, `verified_fixed` or `reopened`. Persistent concerns remain in current
findings with their original identity. Omission cannot close a concern. Reopening
verified-fixed concerns requires new evidence and rationale addressing the earlier
decision. An unchanged ignored concern is labelled historical continuity and
remains unresolved; acceptance needs an exact current review fingerprint, a
code-stage decision on the same code review, or a carried-forward ignore in a
delta re-review.

Requirements review remains independent of the approved design. In a full
review, feature scope, assumptions, callers, tests and failure paths remain
review obligations and the endpoint delta only prioritizes investigation. A delta
re-review is bounded by its assignment `scope`: the repair diff, its prior
findings, and regressions touching the changed paths. Technical review precedes
UX review, and both are fresh after repairs. Selection, current finding
acceptance, deterministic verification and merge authorization remain separate
gates. Rebased merge CI and its explicit per-merge waiver rules are
unchanged.

Optional structured `advisoryEvidence` preserves producing task, original commit,
requirements, argv/cwd, result, durable output reference, dependency files/tests,
platform/toolchain and environmental prerequisites. Reuse retains original
attribution, names the current commit and explains applicability. Changed commits
need a comparison of implementation, callers, tests, fixtures, dependencies,
build configuration, requirements and environment. Missing evidence/objects,
unknown scope, dirty execution or failed/flaky results cannot justify passing
reuse. Original provenance must match retained evidence. Availability and
comparison declarations are worker evidence assessed by reviewers, not a claim
that schema validation independently proves dependency equivalence. Existing
free-text preliminary checks remain advisory. Neither form can supply a lifecycle
verification receipt or bypass rebased merge CI.

`rounds` is an append-only journal keyed by assignment ID, recorded at reservation
and idempotently reused on resume. The original round is bound inside the saved
assignment, including a driver reservation that has not dispatched. The separate
journal reconciles that record after task publication, so interrupted reservation
writes do not create phantom rounds. Each record links its predecessor and stores
launch causes separately from later evidence-backed classifications/corrections.
Supported causes are initial work, newly discovered defect, incomplete repair,
changed requirements, verification/merge failure, recovery, explained other and
unknown. Review evidence can establish an incomplete repair or new discovery; it
cannot establish that a repair introduced a defect without comparison evidence.
Recovery facts are consumed without changing stale-run detection, completion
recovery or worker terminality requirements.

The read-only report at `scripts/issue_lifecycle/continuity_report.py` consumes
exported records and never connects to Swamp, Git or Agenda. It deduplicates
assignment IDs, retains unknown historical causes, separates launch attribution
from review observations, and reports per-issue rounds, elapsed span, first-repair
closure, incomplete-repair evidence, unsupported reopening, requirement coverage,
advisory executions claimed avoided, gate defects and recorded later regressions.
Evidence-backed quality annotations require both `source` and `evidence`; absent
annotations remain unknown rather than becoming zero. Findings persisting after
repair indicate incomplete closure, not proven introduction by that repair.
Only corrections with an explicit `replaces` index update a launch cause, in
journal order; observations leave unknown launch causes unknown. Repair outcomes
use the first eligible review per role whose assignment snapshot already contains
the completed repair decision and whose reviewed commit matches its result.

The frozen pre-change sample and source/version projection references are under
`docs/evaluations/lifecycle-continuity/`. It contains all 16 completed issues
available at capture, 231 distinct observed assignments; historical causes and
first-repair closure are unassessable where their original records lack them.
Its median observed elapsed span is 12,444,562.5 ms; this includes user waits and
recovery and is not active work time. The next 20 distinct completed issues with
at least one new-contract assignment and completion after the frozen timestamp
form the pilot. No future completions are manufactured or lifecycle workers run
to populate it.

```sh
python scripts/issue_lifecycle/continuity_report.py --normalize /tmp/export.json > /tmp/pilot.json
python scripts/issue_lifecycle/continuity_report.py \
  --baseline docs/evaluations/lifecycle-continuity/pre-change-sample.json.gz \
  --pilot /tmp/pilot.json
```

An export has `{results, limited:false}` with each record's `modelName`, `name`,
`specName`, `version`, `createdAt` and parsed `content`. Include all relevant
historical state, agent-task, rounds, driver reservations and recovery versions; paginate or query per
issue to avoid oversized output. Project task content to ID, role, createdAt,
contractVersion, round, before.issue.digest/rollbackId, before.reviewDecisions
(including each decision's ID and result) and evidence (acceptedAt, payload,
payloadDigest); project state to issue digest, phase, receipt, reviewDecisions,
mergeFailures and verification. Normalization omits prompts/prose while retaining
source-version projection digests. The normalized format has schemaVersion,
frozenAt, sourceDigest, timingLimitations and issues; callers may append attributed
quality observations without changing the frozen baseline. Gzip exports are
accepted. Preserve additional timing-map limitations in `timingLimitations`.
Schema version 1 adds `completedRepairDecisionIds` to normalized reviewer
assignments. Older normalized exports remain readable; repair closure stays
unknown when this snapshot correlation is absent.

Comparison stratifies by changed requirements, recovery and gate failures. A
claimed benefit requires less repeated investigation/repair at comparable scope
with no observed reduction in defect detection or safeguard compliance. Report
small-sample uncertainty, missing attribution/follow-up and quality regressions.
The report deliberately makes no automatic improvement claim. Bounded paired
reviewer conversations and their limitations are recorded in the review evaluation
guide; passing contract tests alone are not review-quality evidence.
