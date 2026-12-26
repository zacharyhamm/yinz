---
name: issue-lifecycle
description: >
    Track Yinz development from an Agenda issue through a reviewed plan,
    local worktree implementation, verification, local merge, and completion
    using Swamp. Use to start or resume an issue, review or revise its plan,
    adopt an existing worktree straight into review, or merge an issue through
    this lifecycle.
---

# Yinz issue lifecycle

Use Agenda for requirements, Swamp for durable state/evidence, and local Git
worktrees for development. `@yinz/issue-lifecycle` uses visible Yinz pane workers through
`@yinz/agent`; direct evidence methods never replace workers with headless or
inline work. Operator actions belong to the controlling workflow. PR creation,
fetch/push, remote merge, deployment and notifications to others need separate instructions.
Yinz can notify the user when the controlling turn yields with a pending human
handoff. Activating the notification focuses the control pane.

## Identity and setup

Use one canonical control checkout and its `scripts/issue-lifecycle` launcher for
every operation (`--control` when using another copy); never split stores across
worktrees. Commands below take `--item <returned-id>`, optional only for `adopt`. Human decisions use the
launcher flags `--handoff`, `--request` (or `--request-file -` for text with
quotes) and the selection flags described below; other inputs are JSON via
`--input-file`. Use installed `swamp`/`agenda`, help for unfamiliar flags, JSON
for machine reads, issue-scoped input files and arguments rather than issue text
interpolated in shell.

The control vault `default/AGENDA_WORKSPACE` identifies the existing workspace,
never Agenda's current selection. `--workspace` asserts equality, not an override.
Read workspace identity/item before changing it; let the launcher compute names.
Consult [setup reference](../../../docs/ISSUE_LIFECYCLE.md#one-control-checkout)
for missing configuration, prerequisites and claims.

Inspect `status` before start/resume; never recreate the behavior or reset history.
Trust persisted evidence, not prior conversation. Agenda title/note are
requirements; `drive` compares them on every pass (below). Run `start` from the
control checkout on `main`, or from anywhere with `--new-worktree`: it creates or
adopts `<primary checkout>/.worktrees/issue-<item>` on branch `issue-<item>` from
local `main`. Run from a feature worktree (or a subdirectory), `start` claims that
worktree instead, refusing a detached HEAD and other issues' claims. The claim is
the canonical `workerWorktree`: all new workers retain that directory across
roles, revisions/recovery and later invocations; repeated start does not replace
it. Pending tasks keep their configuration.

Six open issues predate current contracts. When a handoff or status names a
legacy state, read [Legacy states](../../../docs/ISSUE_LIFECYCLE.md#legacy-states).
If `status` fails with `Invalid string length` or `drive` runs out of heap, the
issue predates [compact records](../../../docs/ISSUE_LIFECYCLE.md#persisted-record-size):
with no pending rollback or unresolved task, run `compact` once, then `drive`.

## Adopt an existing worktree

When the user asks to put finished work from an existing worktree through review
and merge, run `adopt` instead of `start`. The user's request authorizes creating
the issue, skipping planning, plan review and implementation, and running the
recorded checks; do not ask again. It never authorizes merge. If the work still
needs design or implementation, use `start`.

1. In that worktree, read `git status`, `git log main..HEAD` and
   `git diff main...HEAD`. `adopt` refuses uncommitted changes: commit leftovers
   that belong to the work, and ask when it is unclear whether they do.
2. Write an issue-scoped JSON record from the source, not from memory:

   ```json
   {"title": "...", "note": "problem, requirements and acceptance criteria",
    "plan": {"summary": "delivered behavior",
             "steps": [{"id": "...", "description": "...", "files": ["..."]}],
             "testingStrategy": "...",
             "checks": [{"id": "...", "command": ["..."], "covers": ["<step id>"]}],
             "assumptions": ["..."]}}
   ```

   Reviewers judge the change against `note`, so state what the work must achieve
   and cover the whole diff in `steps`. Never claim that planning, review or
   testing happened when it did not. Checks follow the
   [check policy](references/planning.md#check-policy). Keep dates out of `title`:
   Agenda schedules items from them. Add `"focusedChecks": true` only when the user
   explicitly chose focused checks over full merge CI, and `agent` as for `start`.
3. From the controlling pane, in the background:

   ```sh
   scripts/issue-lifecycle adopt --worktree <path> --request '<the user words>' --input-file <record>
   ```

It creates the Agenda issue, claims the worktree, records the skipped stages and
drives into technical and UX review. The ordinary findings, repair, verification
and `authorize_merge` handoffs follow. `--item <id>` attaches the work to an
existing pending issue instead; omit `title` and `note`. If a step fails, correct
the cause and rerun the same command: it reuses the issue it created. See
[adoption failures](references/recovery.md#adoption-failures).

## Drive and resume

Optional worker defaults (`agent`) and verification settings (`verification`)
live in the control checkout's `.yinz/issue-lifecycle.json`; `start --input-file`
may override `agent` fields for one issue. Start saves one resolved `workerAgent`
before confirming the claim. The first `drive` launches the planner. See
[worker defaults](../../../docs/ISSUE_LIFECYCLE.md#worker-defaults-and-issue-overrides).

With a saved choice, `drive` infers the session from the controlling pane and
needs no agent input. Outside a pane, supply
`{agent: {session}, control: {session, paneId}}`; launch options
`permissionMode`, `startupTimeoutSeconds` and `timeoutSeconds` are optional.
Explicit `drive.agent.kind` replaces provider settings: supply model/effort or
omit them for provider defaults. Settings persist; ordinary resume is `drive`
with no input. Pending workers and saved revision assignments keep their original
configuration. New workers resolve the control pane's current tab and join its
controller-owned stack. The active layout places the stack in one slot.
Each worker pane carries a `yinz.lifecycle.worker` metadata entry, written at
launch, naming its controller, issue, role and task; read it with
`yinz action list-panes --json`.
Existing workers keep their tabs and submissions. Sessions must
match. Outside the pane environment use saved identity or
`control: {session, paneId}` alongside `agent` (role options for
`agent`/`restart-agent`); no automatic-tab fallback is allowed.

Decision commands (`approve`, `adjudicate-plan`, `decide-review`,
`ready`, and legacy `approve-review-fixes`) and `adopt`, `implement`, `repair`, `refresh`,
`resume-rollback` and `merge` continue with `drive` unless `--no-drive`. Only
after `ready` or `drive`, when drive yields an authorized `integrate` handoff
with no existing merge attempt, does the launcher run merge once and drive again;
`--no-merge` stops before it. Every other chained command stops at an
`integrate` handoff, even an authorized one (for example `decide-review` on a
legacy `ready` state, or `resume-rollback` to `merge`). A merge's full CI gate
can hold the shared lock for hours, so run `ready`, `drive` and `merge` in the
background (or with a timeout of several hours) and wait for their exit. Progress goes to stderr; stdout carries exactly
one handoff JSON. A killed launcher leaves an interrupted attempt for
inspection; it is never re-run automatically.

Wait for the structured handoff, then present the readable result before ending
the controlling turn: issue, plan version/commit, decision and evidence (plan
behavior, steps, tests, assumptions/review, or delivered change, review and
verification checklist). Each presentation ends with a `Next:` line naming the
exact command. Pane/workflow IDs and progress are not completion. Explain
blocker cause/recovery; do not promise a later controller wakeup.

Pending tasks, saved assignments, partial imports, cleanup and a pending rollback
resume **before phase dispatch**. `drive` finishes a pending rollback's saved
intent first; a new explicit rollback may supersede it instead. Drive retries
bounded, correlated recoveries itself: it re-observes the original submission
without resending, retries transient cleanup guards and launch-preflight
transport failures, and blocks with the reason when a budget is exhausted or a
failure needs judgment ([retry classes](references/recovery.md#unresolved-tasks)).
Changed Agenda requirements are refreshed automatically before any approval
(logged; planning restarts in a new generation). After approval, or while a
revision authorization is reserved, drive blocks with the changes and the
approvals a refresh would invalidate. Completed handoffs persist until
superseded. `agent`/`resume-agent` are diagnostics; use the local Yinz agents
skill for pane inspection/dialogs.

The launcher automatically observes the control turn for a blocking question
or confirmed completion with a current human handoff. Continue authorized work
and present the decision and evidence when user direction is needed.

| Phase | Next action after pending work is resolved |
| --- | --- |
| `triaging`, `classified` | Resume a saved triage worker if present, then proceed to planning. |
| `planning` | The planner investigates the source, reproduces bugs when practical, and records acceptance criteria, uncertainties, steps, risks and focused checks. Review each version. Blocking findings allow one automatic targeted revision per generation, then require `authorize_plan_revision`. Present the checks at `approve_plan` because approval authorizes running them. |
| `approved` | `drive` adopts the recorded worker worktree and its branch (or the implementation a rollback kept), rejecting conflicting paths before Git preparation. `prepare_worktree` appears only after accepted close-out cleanup or for a legacy issue. |
| `implementing` | `drive` implements and commits (adopted work skips this), checks for rebase conflicts before fresh technical review, then runs technical and UX reviews in sequence on that commit. Both feed one `address_review_findings` decision. One worker handles the selected repairs, then both roles review the delta. Low findings become follow-ups. Verification failure blocks and a pass yields `authorize_merge`. |
| `ready` | `integrate`, which the launcher merges unless `--no-merge`. An active merge failure blocks: read its log and `repair`. |
| `merged` | `drive` completes the issue without stopping: it records the outcome from the landed receipt, plan and review evidence, files follow-ups and closes the Agenda item, then returns completion. Only after an explicit rollback to `summarize` does it return `summarize` for a corrected outcome. |
| `done` | `complete`. When the user requested cleanup, run `scripts/issue-lifecycle --item <id> closeout` from the requesting pane. |

The launcher never fills `--handoff`: pass the id of the handoff you presented,
as its `Next:` line shows. The behavior derives plan versions, fingerprints,
repair IDs and commits from that exact handoff and rejects it once stale.

| Handoff decision | Controller action |
| --- | --- |
| `authorize_plan_revision` | Supported adjudication, authorization for one targeted revision, or the user's decision that the plan is sufficient despite its findings, below. |
| `approve_plan` | Present the reviewed plan and its checks; `approve --handoff <id> --request '<approval>'` records explicit approval and continues. Existing session authorization within scope suffices; ask only if absent. |
| `prepare_worktree` | Only after accepted close-out cleanup or for a legacy issue: `implement --input-file <{worktree, branch}>` with a deliberately selected worktree; drive continues. |
| `address_review_findings` | Present both reviews' blocking findings together and any follow-ups, and ask which to address. Record the actual direction with `decide-review --handoff <id> --request '<direction>'` plus `--repair`/`--ignore <role/id>` per finding (or `--ignore-remaining`); drive continues and selected repairs go straight to a repair worker. Never select or ignore findings on the user's behalf; only the user's own standing instruction enables `drive --auto-repair`. |
| `approve_review_fixes` | Legacy only (saved before repair planning was retired). Run `drive`, which dispatches the repair worker without the approval; or, with explicit approval, `approve-review-fixes --handoff <id> --request '<approval>'` keeps the saved plan as guidance. |
| `authorize_merge` | Show change, technical review, UX assessment/findings and verification; `ready --handoff <id> --request '<merge authorization>'` records explicit merge authorization, including an existing explicit request and acceptance of remaining findings for this commit. Plan approval does not authorize merge. The launcher then runs merge; add `--skip-ci-request` only for the user's explicit waiver. |
| `integrate` | The launcher runs merge after `ready`/`drive` unless `--no-merge`; other chained commands stop here, so run `merge` (in the background). An existing attempt is never re-run automatically: inspect it, then run `merge` explicitly. Merge serializes rebase onto current local `main`, the selected gate and local fast-forward merge in the control checkout. |
| `summarize` | Returned only after an explicit rollback of the outcome. `summarize {outcomeMet: true, summary}` records the corrected outcome; if it is unmet, keep Agenda open and explain remaining work. It first files each listed follow-up as its own Agenda item (never editing the issue's note); a failed add is retryable. |
| `authorize_closeout` | Legacy offer. Run `closeout` from the requesting pane when the user asks for cleanup. |
| `resume_closeout` | Run `resume-closeout` to finish the saved Git and requesting-pane operation. See [close-out recovery](references/recovery.md#close-out-failures). |
| `complete` | Present completed result and retained cleanup decision/results. |
| `blocked` | Read `status`'s `taskRecovery` first; it names the deterministic recovery for the current pane task. Then read the matching recovery section below, resolve deliberately, then `drive`. |

Before each fresh technical review, including after rollback or a review
repair, `drive` checks the clean issue HEAD against local `main` when
`verification.rebaseProbe` is enabled. A [pre-review conflict](../../../docs/ISSUE_LIFECYCLE.md#pre-review-conflict-check)
blocks before either reviewer launches. Run `repair` without input to recheck
and pass current evidence to an implementer. An optional reason adds context.
If the conflict cleared, run `drive`. Unavailable probes log the reason and
allow review. Correct configuration errors before retrying. Resume existing
workers first. Verification and locked integration check independently.

## Review and authorization

One automatic targeted revision/review is reserved with its exact assignment before
launch per requirements generation. Resume, rollback, restart, manual planning and
reinvocation never replenish it; only refresh with genuinely changed requirements
does. Saved revision authorizations remain valid.

At `authorize_plan_revision`, inspect cited source and explain judgment.
`adjudicate-plan --handoff <id> --input-file <{dispositions}>` binds the
handoff's plan version and review fingerprint. Each disposition has `findingId`,
`disposition` (`resolved`, `rejected`, `downgraded`), `rationale`, nonempty
source `evidence`, plus corrected lower `severity` for downgrade. Supported
dispositions need no extra permission. Preserve original review; stale
inputs/mutations during unresolved assignments are rejected. Accepted unresolved
blocking risk stays blocked for user direction (below). Drive then continues.

The user may always decide the plan is sufficient instead. Only on the user's
own explicit direction (never the controller's judgment), run
`approve --handoff <id> --request '<their words>' --ignore review_plan/<id>`
for each unresolved finding they accept (`--ignore-remaining` for every
remaining blocker) at the current `authorize_plan_revision` or
`approve_plan` handoff. It binds that handoff, plan version and review
fingerprint and records the findings, unresolved, in the approval as deferred:
implementers account for them, full code and UX reviews revisit them, and later
handoffs list them. Bare approval with blocking findings stays refused. The
user's earlier explicit request for this plan and its findings (for example
"defer those findings to code review, approve v3 and implement") suffices; ask
only if absent.

User agency covers discretionary findings only: plan findings via `approve
--ignore`, implementation findings via `decide-review --ignore`, and remaining
findings via merge sign-off with `ready`. It never waives operational
prerequisites (unresolved workers or reservations, an incomplete rollback,
stale handoffs or evidence, changed requirements, missing reviews, failed
verification checks, or merge CI without its separate explicit waiver).

For another revision, present the concrete handoff and obtain authorization for
exactly one targeted revision. `drive --handoff <id> --request '<authorization>'`
binds that handoff and the actual user request; the complete assignment is saved
before dispatch, reused on resume and freshly reviewed. Never infer blanket
approval or ask again for that assignment. Revision, implementation, merge and
CI-waiver authorizations are separate; the driver grants none itself.

Planners/reviewers read [planning](references/planning.md) and
[review](references/review.md); plan/code/UX reviewers also read applicable
[Yinz review dimensions](references/dimensions.md). Preserve unaffected steps,
accepted tradeoffs and finding IDs. Reopening disposed concerns needs new evidence
explaining why the disposition no longer holds. History never replaces current
review; repairs need fresh review. Existing code skips planning only through the
user-requested `adopt`; it always needs real reviews and verification. Never
fabricate evidence. Keep human descriptions in Agenda;
launcher transitions retain evidence and history in Swamp.

Technical review assesses requirements independently of plan compliance.
Even with technical findings, a distinct visible `review_ux` worker reviews the same
full commit and plan version for user impact with an explicit assessment, never
an inferred skip
([design](../../../docs/ISSUE_LIFECYCLE.md#separate-implementation-reviews)).
Present both reviews, assessed UX paths and limitations in the merge handoff.
Direct `review-code`/`review-ux` methods record evidence and never replace the
visible review workers.

At `address_review_findings`, present every pending finding with its role, ID,
severity, evidence and proposed repair, plus any follow-ups. Show previous repair attempts and distinguish
persistent defects from regressions introduced by the repair. Medium findings
require a concrete trigger, consequence and evidence. High and critical
findings also require disposition. The user chooses what to repair or ignore; no
severity forces a repair. `decide-review --handoff <id> --request '<direction>'`
takes `--repair <role>/<id>` and `--ignore <role>/<id>` for each finding the user
chose (roles `review_code` and `review_ux`), or `--ignore-remaining` when the user
ignores every other blocking finding. Unselected findings remain pending.
Ignoring a finding preserves it as unresolved. Repeated drive calls never
authorize or start repairs on their own.

Low findings are follow-ups: they start no round, stay unresolved, and are listed
at `address_review_findings`, `authorize_merge` and `summarize`. The user may
still select one with `--repair`. Completion after merge files each remaining one
as its own Agenda item.

Selected repairs launch a visible `implement_review_fixes` worker directly; there
is no repair plan or approval step. It edits and commits only the selected
repairs, may add focused checks under the check policy, and reports broader work
as unresolved. The original approved issue plan remains intact. The next reviews
are delta re-reviews: they cover the repair diff from the last reviewed commit,
verify the prior findings and report only regressions in the changed paths
([review rounds](../../../docs/ISSUE_LIFECYCLE.md#review-rounds)). In a delta
re-review, an unchanged finding the user already ignored stays ignored. Use
`rollback` to `review_code` or `review_ux` when the user wants a full re-audit.
Resume uses persisted assignments; every additional repair round needs new
direction unless the user gave `drive --auto-repair --request '<their standing
instruction>'`. The instruction covers the current approved plan. Before
approval it survives draft revisions and binds once to the next plan the user
explicitly approves. Changed requirements, replacement of the approved plan or
rollback require a new instruction. Drive repairs blocking findings for up to
two rounds per plan and rollback. Restarting, renewing or withdrawing
(`drive --no-auto-repair`) preserves the count. Reopened findings and every
subsequent round require explicit selection.

Both reviews must remain current. Verification requires user acceptance of
outstanding findings; explicit merge sign-off after presenting them may accept
all remaining findings. Record that acceptance with `decide-review` before
checks, then reuse the same explicit merge request with `ready` after they pass;
do not ask for the same authorization again. `ready` also records acceptance of
remaining findings. User acceptance never waives failed checks or merge CI.
New technical evidence invalidates UX;
code repairs require fresh (delta) technical and UX review plus verification. UX-only
rollback retains matching technical evidence/head and drops UX and downstream
decisions; ready-only rollback retains the pair and exact-commit verification.
Historical records parse without fabricated UX. Already-landed durable receipts
remain facts and merge/close-out replay does not require retrospective reviews.
The bounded [reviewer evaluation](references/review-evaluation.md) measures seeded
scenarios and documents limitations, not current implementation approval.

Keep each worktree's real `target/` isolated: no `CARGO_TARGET_DIR`, changed
`build.target-dir` or shared/copied mutable build artifacts. Fix defects/flakes in
this branch through the worker; a flake is a defect. Plan check commands are
validated when plan evidence is submitted ([check policy](references/planning.md#check-policy));
persisted plans still verify. After both reviews and user decisions, verification
runs a rebase-conflict probe against local `main`, the configured baseline checks,
then the approved issue checks and completed repairs' checks at the exact commit outside the merge
lock, recording exit codes/durations/logs; reviewer checks are advisory. `ready`
needs passing exact-commit verification. Failed verification is not
automatically rerun. When the user explicitly chooses focused checks at the
current plan approval handoff, supply `{"focusedChecks": true}` with
`--input-file` and record the approval and rationale with `--request`. This
omits baselines and reruns the same approved checks after rebase. It still
requires separate `ready` authorization. Otherwise the gate is full merge CI,
with any explicit waiver recorded in `skipCiRequest`. The shared repository lock
covers rebase, checks and fast-forward.

Run expensive worker builds, tests, lint and benchmarks in the issue worktree
with `<control>/scripts/issue-lifecycle-resource -- <command> [args...]` from the
canonical control checkout, even for older worktrees. Record only the underlying
argv in checks. Leave inspection, Git and evidence submission unwrapped.
Verification schedules each check automatically. Merge CI drains two of three
development slots, waiting at most 30 minutes, and keeps them through the gate. Linux applies aggregate
weights of 1000 for merge and 250 for development where delegated. Admission
works without systemd. For delays or missing weights, inspect
`lifecycle-resources` in stderr or the check and merge logs. See
[resource scheduling](../../../docs/ISSUE_LIFECYCLE.md#resource-scheduling)
for lock diagnostics and the `YINZ_LIFECYCLE_RESOURCES=off` escape hatch,
which leaves all required checks in place.

Legacy scoped bootstrap landings use the controller-only [procedure](../../../docs/ISSUE_LIFECYCLE.md#legacy-scoped-merge-bootstrap), including the literal scoped waiver, separate merge sign-off, pinned foreground dispatch, and manual inspection of the rebased candidate. Retain the guarded worktree and its evidence for controller inspection.

## Blocker routing

When the driver reports `blocked`, run `status` first. Its `taskRecovery` block
names the deterministic recovery for the current pane task: `kind`, the
`command` to run, whether it needs the user's request, alternatives, and discard
eligibility with every condition. It is advisory; the named method re-verifies.
Then read the matching section of `references/recovery.md`:

| Blocker family | Recovery section |
| --- | --- |
| Unresolved task, timeout, unknown/expired submission, background work | [Unresolved tasks](references/recovery.md#unresolved-tasks) |
| Dialog, hooks, session/provider/control failure | [Dialogs hooks and sessions](references/recovery.md#dialogs-hooks-and-sessions) |
| Malformed response, transport failure, uncertain delivery | [Uncertain delivery](references/recovery.md#uncertain-delivery) |
| Resource-free structured `launch_rejected` | [Rejected launches](references/recovery.md#rejected-launches) |
| Unusable completed evidence, stopped failure, structured `not_sent` | [Unusable evidence and stopped failures](references/recovery.md#unusable-evidence-and-stopped-failures) |
| Partial import, pane cleanup | [Interrupted imports and cleanup](references/recovery.md#interrupted-imports-and-cleanup) |
| Interrupted rollback/restart | [Rollback and restart](references/recovery.md#rollback-and-restart) |
| Pre-review conflict, review blocker, stale evidence, failed verification | [Review and verification failures](references/recovery.md#review-and-verification-failures) |
| Failed `adopt`, or adopted work changed before review | [Adoption failures](references/recovery.md#adoption-failures) |
| Conflict, failed CI, interrupted integration | [Integration failures](references/recovery.md#integration-failures) |
| Failed close-out after landing, unmet outcome | [Close-out failures](references/recovery.md#close-out-failures) |
| Other free-text reason, requirements/configuration change | [Inspect the blocker](references/recovery.md#inspect-the-blocker) |

If `drive` keeps waiting on a pane task or the user says a worker is done, follow
[Stuck drive or reported completion](references/recovery.md#stuck-drive-or-reported-completion)
before answering.

## Explicit rollback or restart

The actual user request authorizes superseding any prior outcome: no successful
resume, non-delivery proof, `confirmedStopped` or renewed approval is required.
`rollback --request '<request>' --input-file <{step}>` retains prerequisites and
invalidates downstream decisions. Steps: `triage`, `plan`, `review_plan`,
`approve`, `implement`, `review_code`, `review_ux`, `ready`, `merge`,
`summarize`; changed requirements use the legacy `triage` rollback target to restart planning. `restart-agent` takes the
current `taskId` and ordinary agent inputs with the intended running session,
plus `--request`. Identical inputs resume the replacement; another restart
targets its new task ID. Inspect/stop surviving workers before replacements edit
the same checkout. After restart or rollback, run `drive`: it finishes a pending
rollback's saved intent and resumes its replacement without renewed approval,
and a new explicit rollback may supersede pending recovery. History, Git
changes, ownership and increasing versions survive; completed Agenda tasks
reopen. Landed merge and close-out retries reuse receipts.
[Design reference](../../../docs/ISSUE_LIFECYCLE.md) holds persistence and input
contracts.

A worker is complete only after its role evidence is validated, recorded and
acknowledged through its assigned `@yinz/issue-evidence` behavior. Workers start
from the evidence template in their assignment directory and submit through
`scripts/issue_lifecycle/submit_evidence.py` ([planning](references/planning.md),
[review](references/review.md)). Final prose is never evidence. Workers may invoke
only their own submission and receipt query; approvals, rollback, merge and
Agenda mutations remain controller operations.

If evidence is accepted but the pane keeps reporting background work, `drive`
returns a `blocked` handoff after bounded timeouts and repeats it on later calls
until `resume-agent` observes the pane again.
Only the user's explicit authorization permits `accept-submission` with
`{taskId, request}`. It imports the accepted receipt through the ordinary import
after current requirement and worktree checks, records the request on the task
and never prompts or closes the pane. Otherwise inspect the pane and use
`resume-agent`.

If a provider ends without accepted evidence, keep the task unresolved. Use
`continue-agent --request '<request>' --input-file <{taskId}>` to ask that same
retained conversation to submit its existing findings. The guarded continuation
is saved before delivery and resumes by its original ID. Do not repeat the
investigation. Missing original context blocks supplementation and never
authorizes a replacement review.

`discard-agent --request '<request>'` discards an unresolved task whose work
cannot be used. The behavior verifies one basis itself: a terminal failure (it
re-waits the original submission and requires fresh idle status), a
resource-free rejected launch (its durable launch receipt), or a completed worker
without accepted evidence, which it freshly observes listed and idle. A pane
missing from its session is unobservable, not stopped: it may have warped to
another session or outlived its server. Its refusal names each failed condition.
Add `confirmedStopped: true` through `--input-file` only when the behavior says
it cannot observe a completed worker and you have confirmed the stop. Lifecycle state must still match the task's
dispatch snapshot. Discard saves intent and fences submissions before marking the
task discarded; it never stops work, undoes changes or relaunches. Inspect any
changes before assigning replacement work, and correct a rejected launch's
configuration in a new `agent` request. Malformed responses, transport failures
and uncertain launches remain ineligible; an explicit rollback or restart can
supersede them. Rollback and restart likewise fence the old submission before
changing parent state. Accepted evidence is persisted before cleanup, and import
recovery never reparses chat or repeats the worker.
