# Lifecycle recovery

Read this reference only when `drive` reports `blocked` or keeps waiting on a pane task; use the matching section
below. Ordinary operation and explicit restart/rollback routing are in the
[skill](../SKILL.md). Persistence and protocol facts are in the
[design reference](../../../../docs/ISSUE_LIFECYCLE.md); states that predate
current contracts are in [Legacy states](../../../../docs/ISSUE_LIFECYCLE.md#legacy-states).

## Inspect the blocker

A failed or interrupted step is not completion. Read `status`, the exact workflow
run and Git before retrying. Use Swamp workflow history and data commands, not
edits to internal `.swamp/` files; check `swamp help workflow history` and
`swamp help workflow resume` for the installed schema. `state` is the current
resource and events retain history. Preserve the worktree for diagnosis.

Blocker reasons are free text. If none of the sections below fits, inspect the
recorded assignment, saved response, child state, requirements, configuration and
exact run before selecting an action. Never manufacture evidence or reset history
to advance. A workspace mismatch requires inspecting the control vault setting;
changing it does not migrate an issue. Restore the issue's original workspace to
resume it, rather than recreating it.

Changed Agenda requirements are refreshed by `drive` itself before any approval.
After plan approval, drive blocks with the handoff's `requirementsChange`: the
changes and the approvals a refresh would invalidate. Present both; with the
user's direction run `refresh` (drive continues and regenerates the affected
plan/review evidence), or restore the previous Agenda text. While a revision
authorization is reserved, refresh refuses: with the user's direction roll back
to `triage`, which records that request as planning feedback. Reconcile
already-applied transitions first as described below.

## Unresolved tasks

Start with `status`.`taskRecovery`: it classifies the current task from durable
records and names the command (see
[completion diagnostics](#completion-and-stale-run-diagnostics)). An unresolved
pane task blocks ordinary mutations and replacement workers. `drive` resumes the
original task and submission, including partially applied results;
`resume-agent` provides lower-level observation. A timeout does not authorize a
restart or a new prompt. Do not rerun `agent` as an automatic retry.

Drive retries these correlated failures itself, within a budget per drive
invocation. Every retry re-observes the original task: it never resends a
prompt, never spawns after a launch intent and never answers a dialog.

| Class | Applies when | Budget |
| --- | --- | --- |
| `long_wait` | An ordinary wait timeout of the original, acknowledged busy target: phase `spawned`, `waiting`, `background`, or `submitting` with the same submission's started delivery; not-ready reason absent, `not_idle`, `unresolved_turn` or `unconsumed_input`. | 48 read-only waits of the task's `timeoutSeconds` |
| `reobserve` | The child completed and its evidence is accepted (completion unreconciled), or a fresh recorded transport error after submission. | 2 attempts, after 1 s and 5 s |
| `cleanup` | Close-completed refused by a transient guard on the same worker, conversation and submission: busy, background work, an unresolved accepted turn, or an in-flight prompt write or control operation. | 6 attempts, after 2 s to 60 s (about 127 s) |
| `preflight` | A launch-preflight transport failure before any launch intent was saved. | 3 attempts, after 5 s, 15 s and 30 s |

All classes share an 8-hour deadline per drive invocation. Budgets are never
persisted: when drive reports a budget exhausted, rerunning drive is an explicit
act that starts a new one. These must stay blocked for a deliberate decision:
uncertain delivery (an unacknowledged interruption, or a timeout without a
correlated busy observation), the submission's own `interrupted` outcome,
`failed` provider or host failures, missing typed evidence, `not_sent`,
`target_changed`/`target_closed`, `needs_input` dialogs, `status_unavailable`,
`hooks_unavailable`, identity mismatches, uncertain or rejected launches, runner
exceptions with no recorded reply, pending discards, an undelivered continuation
and cleanup refusals of identity or correlation.

Pane input during an accepted turn ends only the prompt's own observation as
`interrupted`; the child then keeps observing the same submission, which input
cannot end. Only that submission's own `interrupted` result is terminal. Then
neither `continue-agent` (it needs a completed worker) nor `discard-agent` (it
needs `failed` or `not_sent`) applies: only `restart-agent` or `rollback` with the
user's request does.

A blocker saying the task has an accepted Swamp evidence submission but its pane
still reports background work means `drive` stopped after bounded timeouts.
Repeated `drive` calls present it unchanged until `resume-agent` saves a newer
observation. Present the task, commit and reported background task IDs, and
inspect the pane. When the handoff says Yinz has not confirmed that the foreground
turn ended, confirm that the pane is idle at its prompt. Run `resume-agent` to
observe it again. If the user explicitly authorizes importing the accepted
evidence instead, run `accept-submission` with `{taskId, request}` and their
actual request, then `drive`. It never prompts or closes the pane. It requires
this stall, a child observing background work after its turn's answer, or a
closed pane. A dirty worktree or moved HEAD blocks it. Rollback would discard the accepted evidence;
use it only when the user wants that.

`needs_input`, interruptions, target replacement and timeouts are not successful
evidence. Unknown or expired submissions without a validated saved terminal proof
remain unresolved; inspect the retained pane and state before any explicitly
requested rollback or restart. Background
tasks require another observation of the same conversation's final idle answer
before success. A closed Claude pane can still complete through a retained proof
that drive observes automatically; see [design §Qualified completion after
closure](../../../../docs/ISSUE_LIFECYCLE.md#qualified-completion-after-closure).
Completed handoffs persist across resume; changed state or assignments,
including rollback/restart, invalidate superseded handoffs.

If dispatch stopped before the child saved initial state, `resume-agent`
initializes that original task under the child execution lock using its saved
configuration and prompt. Existing child state is validated and resumed. Pending
tasks keep their original directory, placement and provider settings.

## Stuck drive or reported completion

When `drive` keeps waiting on a pane task, or the user says its worker is done,
check these before answering. Never tell the user a submission is unrecorded from
the lifecycle phase alone; the phase changes only at import.

1. Run `status`. Its `results` include the task's submission record when one
   exists. `status: accepted` with the task's `id` as `assignment.taskId` and its
   `submission.assignmentDigest` as `assignment.digest` means the evidence is
   recorded. A `background_work` diagnostic, which also reads background work
   from the worker's agent row in the latest response, names `accept-submission`
   when the receipt is accepted. The evidence behavior is the agent-task record's
   `submission.behaviorName` (`issue-evidence-<task id>`); every other
   `behaviorName` in `status` names the `issue-agent-...` worker behavior, whose
   UUID differs. To query the submission directly, use that name and
   `submission.controlDir` with the remote Swamp variables unset, as `status`
   does:
   ```sh
   env -u SWAMP_SERVE_URL -u SWAMP_SERVER_URL -u SWAMP_REPO_DIR -u SWAMP_WORKFLOWS_DIR \
     swamp data query 'behavior("<submission.behaviorName>") && name == "submission"' \
     --repo-dir "<submission.controlDir>" --select content --single --json
   ```
2. Run `yinz agent status <worker pane> --conversation <conversationId> --json`
   with `paneId` and `conversationId` from `status` `workerObservation`. Read
   `agents[0].agent.state`, `agents[0].ready`, `agents[0].background` and
   `agents[0].background_tasks`. `background: true` with no task IDs rests on
   Claude's session registry or an older Yinz build.
3. Read the `drive` stderr lines `Continuing original pane task ...` or `Stopped
   observing pane task ...` for `phase`, `agentState`, `backgroundTasks` and
   `submissionAccepted`.

Accepted evidence with a pane that reports only background work is the stall in
[Unresolved tasks](#unresolved-tasks): `drive` blocks, and the user may authorize
`accept-submission`. Prefer it to rollback, which discards the accepted summary,
commit and deviations.

While the task is unresolved, never close the worker pane, run `agent
close-completed`, or send it prompts or steering text to make it finish. Answer
startup dialogs and permission prompts deliberately, as described in [Dialogs hooks
and sessions](#dialogs-hooks-and-sessions). Closing a pane without a retained
completion proof leaves its result `target_closed`; only accepted evidence
(`accept-submission`) or an explicitly requested rollback or `restart-agent` can
then resolve it.

## Dialogs hooks and sessions

Address startup dialogs deliberately in the visible pane using the local Yinz
agents skill. A timeout does not authorize answering them automatically. Missing
or stale Codex, Muse or AGY hooks fail preflight; inspect `yinz hooks status
--agent KIND`. Hooks are not installed automatically.

Missing sessions, failed control-pane lookup, provider failures and session
mismatches block new launches. Inspect the session and saved configuration. New
workers require control identity and the matching session, with no automatic-tab
fallback. Existing workers resume their original submissions and tabs. After
deliberately resolving a dialog or other blocker, `drive` again.

## Uncertain delivery

An uncertain spawn is never automatically retried. Inspect the retained session,
pane and saved response. Malformed or mismatched evidence, transport failures,
unknown submissions, uncertain delivery, retained resources and active workers
cannot be discarded as rejected launches. Explicit rollback or restart may
supersede their assignments without proving a terminal outcome. Text alone
cannot establish non-delivery; the structured `prompt_delivery` protocol is in
[design §Pane tasks](../../../../docs/ISSUE_LIFECYCLE.md#pane-tasks).

## Rejected launches

`discard-agent --request '<the operator request>'` verifies the original task
identity, lifecycle state still equal to the task's original snapshot, and a
durable `launch_rejected` whose launch receipt proves non-execution or process
exit with completed cleanup (or a saved structured rejection retaining no pane,
submission, background work or other resources). Malformed responses, transport
failures, responses retaining resources and uncertain launches remain blocked
for discard.

After explicitly discarding a resource-free rejection, correct configuration
(for example unsupported effort) in a new `agent` request; nothing relaunches
automatically. The old configuration stays recorded; neither resume nor discard
changes it or launches a replacement. Standalone `@yinz/agent` callers need a new
behavior identity with corrected inputs. Explicit rollback or restart remains
available for uncertain launches.

## Unusable evidence and stopped failures

Inspect the response and worktree before assigning replacement work.
`discard-agent` with the actual operator request checks the matching original
task identity and unchanged lifecycle snapshot, then verifies its basis itself:
it re-waits a terminal failure's original submission and requires fresh idle
status, and freshly observes a completed worker's pane listed and idle. The
[discard bases](../../../../docs/ISSUE_LIFECYCLE.md#discard-bases) table lists
what each basis needs. A refusal names every failed condition. Add
`confirmedStopped: true` only when the behavior says it cannot observe a
completed worker and you have confirmed the stop yourself. A pane absent from
its session is unobservable, because it may have warped to another session or
outlived its server; look for it in every session before attesting.

For prompt preparation, `clearing_draft` and `pending_submission` block discard
until writes drain. An empty composer is not required: preparation may leave a
marker or draft. Inspect the composer before reuse. Missing structured delivery
evidence cannot be replaced by explanatory text.

Discard records the reason on the task and preserves correlated failure separately
from fresh status. Lifecycle state is unchanged. It cannot stop active work,
undo source changes, resend, respawn, close a pane or mark an issue successful.
Inspect changes before replacement work; a replacement requires a separate
explicit request. Failed, blocked and unusable-result panes remain visible.

## Interrupted imports and cleanup

If a state-changing transition was saved but the final task-completion write
failed, `resume-agent` validates the completed result's identity and reconciles
the task without repeating the transition or event write. This works even if
Agenda requirements changed afterward: reconcile first, then `refresh`.
Unapplied evidence still needs fresh requirements. Implementation reports leave
lifecycle state unchanged, so their recovery checks requirements and retries the
evidence write.

Accepted evidence and task completion are durable before the worker is closed
with a conversation- and submission-guarded command. Cleanup is independently
retryable through `drive` or `resume-agent` without replaying accepted evidence.
Cleanup discards a worker's draft or unconsumed input; `unconsumed_input` never
blocks it and needs no recovery or terminal verification. A rejection names the
failed guard (changed conversation, not idle, another latest submission,
background work or an in-flight control operation). `taskRecovery` kind
`retry_cleanup` shows the saved refusal and whether it is retryable: drive
retries transient guards on the same worker within the `cleanup` budget; resolve
any other cause deliberately. A retried `worker is Busy, not idle` can close the
pane after a user typed into a completed worker; the provider conversation
survives. Failed, blocked, superseded and unusable-result panes stay available
for inspection. Closing the last worker releases the region.

## Rollback and restart

An explicit user request authorizes superseding any prior assignment, including
running workers, missing sessions, expired submissions, uncertain launches and
malformed evidence. Record the actual request. Do not demand successful resume,
proof of non-delivery, a terminal provider result, `confirmedStopped` or another
permission question. Ordinary timeouts do not authorize automatic restart.

`rollback` takes `step` and the user's `--request`. Steps are `triage`, `plan`, `review_plan`,
`approve`, `implement`, `review_code`, `review_ux`, `ready`, `merge` and `summarize`. It retains
preceding evidence and invalidates decisions from the selected step onward;
prerequisites still apply (for example, `review_plan` needs a plan). Changed
requirements require rollback to `triage`. Completed Agenda tasks are reopened
with descriptions preserved, and plan versions keep increasing.

Rollback archives original state, assignments, failures and partially applied
evidence. A new rollback ID fences old results even at the same phase. It
preserves Git changes, worktrees, branches and ownership: it does not reset Git,
abort a rebase, undo a landed merge or close old panes. Inspect and stop surviving
workers before a replacement edits the same checkout. Superseding an assignment
does not establish that its process stopped.

Before replacing a merge attempt, rollback consults its durable Git receipt under
the repository merge lock. A landed merge stays in history; `merge` and
`summarize` retries reuse its receipt. Returning earlier starts a new sequence of
review and authorization for subsequent edits. Resolve conflicts in the
retained worktree. A proven clean rebase alone preserves reviews.

After rollback, run `drive` to the next handoff (or the ordinary command for the
selected step). For worker steps, `restart-agent` combines rollback with a new
assignment using the current `taskId`, role, actual `request` and ordinary agent
options. Select the intended running session; the old one may be gone. Omitted
optional settings use provider defaults. The replacement has new task, behavior,
pane and submission identities. Identical restart inputs resume that replacement;
another restart must target its new task ID with a new request.

Recovery intent is saved before Agenda, state or assignment changes. If
interrupted, `drive` finishes that intent before anything else and resumes its
exact saved replacement, if any, without another approval. `resume-rollback
--no-drive` finishes the intent and stops before `drive`; a plain
`resume-rollback` continues with `drive` like the other chained commands. Either
command still resumes a saved restart replacement in the same checkout, so
inspect or stop surviving workers before running either. A failure reports
`Rollback is incomplete`; rerunning drive retries the saved intent. Ordinary
mutations wait for pending recovery. A new explicit rollback may supersede it without finishing
it first, preserving the old intent in history. This also supports changed
requirements or a different restart step. `status` includes the latest recovery;
`recovery-<id>` and `agent-task-<id>` retain recovery and superseded assignment
records.

## Review and verification failures

Address remaining plan blockers at `approve_plan` through supported adjudication
or the user's explicit deferral. The [authorization rules](../SKILL.md#review-and-authorization)
also cover the legacy `authorize_plan_revision` handoff.
Technical and UX reviews cover the same commit or its proven clean replay before one
`address_review_findings` handoff for demonstrated medium defects and high or
critical findings. Low findings are
follow-ups and never block. Present findings and ask which to repair or ignore;
any severity may be accepted by the user. Use `decide-review --handoff <id>
--request '<direction>'` with `--repair`/`--ignore` role-qualified finding
references; the behavior binds the exact review fingerprint from that handoff.
Selected repairs go straight to the `implement_review_fixes` worker. Repairs
require fresh, delta-scoped technical and UX reviews and verification; roll back
to `review_code` or `review_ux` for a full re-audit. The user may sign off on
merge with outstanding findings; preserve them as unresolved. Resume interrupted
repair assignments using their original submissions. Explicit `restart-agent`
for `implement_review_fixes` retains selected scope; `plan_review_fixes` restart
is refused (discard a legacy planner and `drive`). Ordinary rollback invalidates
finding decisions. If a delta finding lacks a changed path or a supported
before/after comparison, let the reviewer correct the submission. Leave
pre-existing concerns for a later full review or follow-up.

Auto-repair hands back after three automatic rounds. A legacy request without
`maxRounds` stops at two unless the user explicitly renews it. Drive stops
earlier on a reopened finding, a persistent disputed or unresolved repair,
or a changed plan or rollback. Show the remaining risk and prior attempts
and obtain the user's selection for these findings. Never supply the
standing request as a new
decision. Renewal cannot reset the count. A failed, unaccepted or stale
UX assignment never counts as approval; resume its original saved submission. Existing
code skips planning only through the user-requested `adopt` and still needs real
reviews and verification; never fabricate evidence. Stale review cannot cover a new plan or repaired implementation.

Rollback to `review_ux` retains matching technical review and implementation head,
but clears UX, verification, merge authorization and attempt eligibility. Rollback
to `review_code` or earlier clears both reviews. Ready-only rollback retains both
reviews and same-commit verification. A new technical review clears prior UX.

For a [pre-review conflict](../../../../docs/ISSUE_LIFECYCLE.md#pre-review-conflict-check),
the blocked reason shows the issue and local `main` hashes, JSON-quoted paths
and any omitted count. Decode `\u003b` as a semicolon. No reviewer or check
has run for this pass and there is no failed verification to rerun.

- Run `repair` without input. It probes again and passes a confirmed conflict
  in `lastFailure` to the implementation worker for deliberate resolution on
  local `main`. An optional reason adds context. Each confirmed repair has
  a new request ID so it can launch another implementer even at unchanged HEAD.
- If the conflict cleared, run `drive`. Without a conflict or recorded failure,
  repair needs a reason. If the checkout moved during the check, inspect and
  restore the intended clean branch and commit before trying `drive` again.
  Follow the adoption instructions below for amended adopted work.
- A disabled or unavailable probe allows review. Check the logged reason for
  unavailability. Fix invalid control settings before retrying. Resume any
  dispatched review through ordinary task recovery. Final verification and
  the authorized merge under lock still check independently.

For a failed verification, read the checklist and each failing check's log.
`repair` needs no input: the recorded failed probe, baseline and plan checks and
their log names become `lastFailure` for the implementation worker, which reads
the logs itself; add a reason only for context the logs lack. A rebase-probe
conflict tells the worker to rebase onto local `main` and resolve each conflict
deliberately. Baseline checks run at the un-rebased commit, so a baseline
failure in code the branch did not change may come from its older base; the
worker then rebases onto local `main` when `main` already fixes it.

For verification and merge CI repairs, let `drive` compare the result with
the reviewed changes. A proven clean rebase alone carries both reviews. Any
additional fixes get technical and UX review of the delta. Conflict resolutions
need fresh reviews. If Git cannot establish a clean replay, inspect a stale
checkout before recovery and expect full review for an unproven repair.
Verification and merge authorization apply to the new commit in every case.
`drive` never automatically reruns failed verification or runs
repair. Only an environment failure at the same reviewed commit permits an
explicit `verify` rerun. A dirty worktree or changed branch/HEAD must be inspected
and repaired or restored to the reviewed commit before same-commit verification.
Every run stays in event history. An empty checklist or cancelled run is not
successful verification. Reviewer-reported checks remain advisory for structured
plans.

Treat flakes and timeouts as defects: record, investigate and fix them in this
branch. A passing diagnostic rerun alone does not resolve failure. When `/tmp`
space is insufficient, managed tests support `YINZ_TEST_TMPDIR` in a short private
directory on a larger filesystem; set `TMPDIR` there for other fixtures. Keep it
outside Git worktrees so fixtures do not inherit repository identity.
A tmpfs parent such as `/dev/shm/yz-<uid>` is supported and avoids disk stalls;
create it with mode 0700 and leave several GiB free. Tests that need a repository
the Bubblewrap sandbox accepts use `/tmp` instead when the parent is under a path
the sandbox reserves, such as `/dev` or `/run`.

## Adoption failures

`adopt` checks the worktree, branch, commits and claims before creating the
Agenda issue. After that, correct the reported cause and rerun the same command:
it finds its unfinished issue by the branch marker in the note and leaves the
title and note unchanged. If they need correction, edit them in Agenda, then run
`refresh --no-drive` before rerunning `adopt`; plain `refresh` starts planning.

| Report | Recovery |
| --- | --- |
| Check policy or plan evidence refused | Correct the record's `plan` and rerun `adopt`. |
| Worktree not clean, or no longer at the recorded commit, during `adopt` | Commit the intended changes and rerun `adopt`. |
| `drive` blocks because adopted work changed before its first review | Commit the intended changes, `rollback --request '<request>'` to `review_code`, then `drive` to review the new commit. |
| Requirements changed after adoption | `refresh --no-drive` voids the record; then run `adopt --item <id>` with a record of the work against the new requirements. Plain `refresh` starts planning instead. |
| Already adopted with a different record | Run `drive` to keep the recorded plan and merge gate. To replace them, `rollback --request '<request>'` to `plan`, then run `adopt` again without driving in between. |
| Issue already has a plan | It is already adopted or planned: run `drive`. |

To restore a skipped stage, roll back to `review_plan` (a worker reviews the
recorded plan) or `plan` (a worker plans again). Both continue through approval
and an implementation worker in the same worktree.

## Integration failures

Waiting for the repository lock is not a FIFO queue. Let the current integration
finish; never remove another process's lock or move `main` manually while it
runs. Per-issue locking does not replace the shared integration boundary.

Verification probes outside the lock. By default, a new queued merge probes
current local `main` again after acquiring the lock and before reserving build
slots, even with focused checks or a CI waiver. Cancelling during the probe or
slot wait leaves the same attempt available for an explicit `merge` retry.

If the probe reports conflicts, read the failed receipt or the `blocked`
handoff's attempt summary. No gate ran, so there is no CI log. The summary
names both commits, quotes paths from the first conflicting commit and counts
distinct additional paths omitted. Unusual names use escaped byte strings
as described in [merge-gate evidence](../../../../docs/ISSUE_LIFECYCLE.md#merge-gate-evidence).
The issue branch stays attached and clean. Run `repair` without input to give
the implementation worker the recorded conflict. Rebase the retained branch
onto local `main` and resolve each conflict deliberately. Earlier verification
stays in event history. Obtain fresh technical and UX reviews, verification
and merge authorization for the repaired commit.

On merge-gate failure, show the attempt summary, failed phases/tests and log path
from launcher output or the blocked handoff. Read the reported log
(`ci-check.log` for full CI, or `focused-check-<n>.log` for a focused check) and
investigate the cause. `repair` attaches the recorded summary and log to `lastFailure` for the
next implementation worker; a reason adds only what the log lacks. A test that
also failed in earlier attempts is named as recurring in the summary; a flake is
a defect. Fix the cause in this branch and obtain current review/verification
before retrying. Earlier attempts remain in `mergeFailures` and the next
receipt's `previousAttempts`; retry must not hide them.

If the probe is clean, unavailable or disabled in the control checkout
(`verification.rebaseProbe` set to `false`), the actual rebase under the lock remains
authoritative and can leave the worktree mid-rebase. For conflicts,
dirty worktrees, changed targets or interrupted integration, inspect Git and the
exact persisted run to determine whether rebase, verification or merge completed.
Resolve conflicts deliberately in the retained worktree, record the repair and
refresh review evidence before integration. Never silently abort rebase,
reset/discard changes, delete branches or force a merge to make a retry appear
clean. Failed worktrees stay available for diagnosis.

The plan's selected gate still applies after repair. A full CI waiver requires
the user's explicit request for that merge, recorded with its scope in
`skipCiRequest`.

## Close-out failures

Check `closeout.git`, `gitResult`, `pane` and `failure` in status.
Unmerged commits or local changes keep the worktree and pane open. Resolve
the reported cause and run `resume-closeout`. Recovery reuses the saved Git
progress and the requesting pane's reference. When a legacy or outside-pane
request has no reference, run `closeout` in the pane you want to close.
See the [lifecycle guide](../../../../docs/ISSUE_LIFECYCLE.md#optional-resource-close-out).

## Completion and stale-run diagnostics

Read `status` for `workerObservation`, `diagnostics` and `taskRecovery`.
`taskRecovery` is computed from durable records and is advisory: the method it
names re-verifies every condition. It reports `kind`, `taskId`, `role`,
`summary`, `command` (`{method, input}` or null), `requiresUserRequest`,
`alternatives`, `discard` (`eligible`, `basis` and the condition lists for
rejected launch, terminal failure and completed worker), and `lastError`. Request
inputs show the placeholder `<the user's actual request>`; substitute the user's
actual words, never invented ones. Kinds:

| Kind | Meaning |
| --- | --- |
| `none` | No pane task needs recovery; follow the current handoff. |
| `finish_rollback` | A rollback is pending; `drive` finishes its saved intent. The launcher's `resume-rollback --no-drive` finishes it and stops before `drive`, but still resumes a saved restart replacement; inspect surviving workers before either. |
| `finish_discard` | A recorded discard is unfinished; `drive` completes it first. |
| `retry_cleanup` | The result is imported but cleanup was refused; drive retries a transient guard, otherwise inspect. |
| `resume` | A bounded retry class applies, or background work has no recorded failure yet; `drive` re-observes without resending. A recorded background failure other than a correlated timeout or transport error gets the discard, `interrupted`, `dialog` or `inspect` kind instead. |
| `discard` | A rejected launch or terminal failure is eligible; `discard-agent` with the user's request. |
| `continue_or_discard` | A completed worker has no accepted evidence; `continue-agent` (unless cleaned up) or `discard-agent`, each with the user's request. |
| `continuation_unsent` | A saved continuation never reached the worker; rerun `continue-agent` with the same request. |
| `interrupted` | `drive` observes the submission; its own `interrupted` leaves only `restart-agent` or `rollback`. |
| `dialog` | Resolve the dialog deliberately in the pane, then `drive`. |
| `inspect` | No automatic or discard route applies; inspect, then restart or roll back only with the user's request. |

An accepted receipt with `completion_unreconciled` means the child reports
completion: `drive` (or `resume-agent`) validates and imports the original result
without invoking the worker again. `evidence_waiting_for_completion` and
`background_work` retain the completion fence; continue observing the original
submission. With accepted evidence, `background_work` also names
`accept-submission`, which requires explicit user authorization. Neither transcript EOF nor pane closure proves termination. A
qualified retained submission can supply the proof after closure; an expired or
unavailable record cannot.

`worker_identity_mismatch` or `child_state_missing` requires inspection of the
recorded assignment and original child. Never substitute a replacement
conversation or resend the prompt. A controller interrupted after evidence or
completion persistence resumes the same task; duplicate recovery preserves the
existing import/event and cleanup guards.

`workflow_running_after_issue_done` names the exact historical run whose status
conflicts with lifecycle completion. Inspect that run with the command in its
`action` and inspect controller liveness separately. Do not infer a live or dead
controller from workflow status or elapsed time. No historical run is rewritten
by this diagnostic. `workflow_history_unavailable` means status could not inspect
history; it makes no claim about run liveness.
