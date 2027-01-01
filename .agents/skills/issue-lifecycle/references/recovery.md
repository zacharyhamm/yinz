# Lifecycle recovery

Use the matching section when `drive` blocks, keeps waiting, or the user
reports completion. For normal operations see the [skill](../SKILL.md).
For older records check [legacy states](../../../../docs/ISSUE_LIFECYCLE.md#legacy-states).

## Inspect the blocker

Run `scripts/issue-lifecycle --item ID status` from the control checkout.
Read [taskRecovery](#completion-and-stale-run-diagnostics), the exact workflow
run and Git status. Preserve the worktree. Use `swamp help workflow history`
and `swamp help workflow resume` for installed syntax. Never edit `.swamp/`,
reset history or manufacture evidence.

- For an unfamiliar error, compare the saved assignment, response, child
  state and configuration against current requirements.
- For a workspace mismatch restore the issue's original control vault setting.
  Changing it cannot migrate an issue.
- Reconcile [partial imports](#interrupted-imports-and-cleanup) first.
  Before approval `drive` refreshes changed Agenda text. After approval show
  `requirementsChange` and the decisions a refresh would invalidate. Follow
  the user's direction to restore the text or run `refresh`. A reserved
  revision blocks refresh. Use an authorized rollback to `triage` instead.

## Unresolved tasks

An unresolved task blocks ordinary changes and replacement workers. `drive`
resumes the original assignment. `resume-agent` observes that task directly.
Never retry by running `agent`, resending a prompt or repeating an uncertain
spawn. Timeouts never authorize answering dialogs or restarting workers.

`drive` retries only correlated failures. Each task has these budgets.
All share an eight-hour deadline. Another `drive` starts fresh budgets.

| Class | Eligible observation | Retry budget |
| --- | --- | --- |
| `long_wait` | Fresh timeout on the original busy target. See below. | 48 waits of `timeoutSeconds` |
| `reobserve` | Completed child with accepted evidence, or fresh recorded transport error after submission | After 1 and 5 seconds |
| `cleanup` | Transient close guard on the same worker, conversation and submission | After 2, 5, 10, 20, 30 and 60 seconds |
| `preflight` | Transport error before any saved launch intent | After 5, 15 and 30 seconds |

A long wait requires matching worker identity and any reported server, turn
and directory. The not-ready reason must be absent, `not_idle`,
`unresolved_turn` or `unconsumed_input`. Startup (`spawned`) can precede
submission. `waiting` needs acknowledgment or a turn ID. `submitting` needs
the original acknowledged `started` delivery. `background` already establishes
an answer. A transport error cannot reuse an earlier timeout.

Input can interrupt prompt observation while the accepted turn continues.
Let `drive` wait on the original submission. If that submission itself returns
`interrupted`, only [restart or rollback](#rollback-and-restart) applies.
Unknown or expired submissions stay unresolved without a retained proof.
A closed Claude pane may have [qualified completion evidence](../../../../docs/ISSUE_LIFECYCLE.md#qualified-completion-after-closure).

## Stuck drive or reported completion

Check these before answering. The lifecycle phase changes at import, so it
cannot tell you whether a worker already submitted evidence.

1. In `status.results` look for `status: accepted`. Match `assignment.taskId`
   to the task's `id` and `assignment.digest` to `submission.assignmentDigest`.
   For a direct query use the task's `submission.behaviorName`
   (`issue-evidence-<task id>`) and `submission.controlDir`. The worker's
   `issue-agent-...` behavior has a different UUID.

   ```sh
   env -u SWAMP_SERVE_URL -u SWAMP_SERVER_URL -u SWAMP_REPO_DIR -u SWAMP_WORKFLOWS_DIR \
     swamp data query 'behavior("<submission.behaviorName>") && name == "submission"' \
     --repo-dir "<submission.controlDir>" --select content --single --json
   ```

2. In the worker session, set `pane` and `conversation` from the
   `workerObservation` fields `paneId` and `conversationId`.

   ```sh
   yinz agent status "$pane" --conversation "$conversation" --json
   ```

   Check `agents[0].agent.state`, `ready`, `background` and `background_tasks`
   on the matching row. Claude's registry or an older Yinz may report
   background work without task IDs.
3. On stderr look for `Continuing original pane task` or `Stopped observing
   pane task`. Check `phase`, `agentState`, `backgroundTasks` and
   `submissionAccepted`.

Two consecutive ordinary timeouts with accepted evidence and reported
background work can trigger `backgroundStall`. Report the task, commit and
background IDs. If the foreground answer remains unconfirmed, inspect the
pane for an idle prompt. Run `resume-agent` for a new observation. Until then
`drive` repeats the blocked handoff.

**Import exception.** Only with explicit user authorization run
`accept-submission --input-file FILE` with `taskId` and the user's `request`,
then `drive`. The current running task needs a matching accepted receipt and
a current stall, post-answer `background` phase or `target_closed`.
[Import checks](../../../../docs/ISSUE_LIFECYCLE.md#acceptance-and-import)
still apply, including the clean evidence commit for implementation and
repair. This skips waiting, prompting and pane closure. Use ordinary resume
for a completed child. Rollback supersedes the accepted result.

Never close, steer or run `agent close-completed` on an unresolved worker
to force completion. Address startup and permission dialogs deliberately.

## Dialogs hooks and sessions

Inspect `needs_input` in the visible pane with the Yinz agents skill.
Check Codex, Muse or AGY hooks on the worker host with
`yinz hooks status --agent KIND`. For AGY add `--project-dir WORKTREE`.
Install missing or stale hooks explicitly. For `hooks_unavailable` check
the installed binary and provider configuration.

New workers need a live control pane and matching session. Check provider
settings and session identity. Never substitute another tab or conversation.
Existing workers resume their saved placement. Resolve the cause, then `drive`.

## Uncertain delivery

Inspect the saved response, session and original pane. For a pending launch
use `yinz agent launch-status SAVED_ID --json`. Missing or malformed replies,
transport errors and uncertain legacy launches cannot prove rejection.
Use structured [prompt delivery](../../../../docs/ISSUE_LIFECYCLE.md#pane-tasks)
evidence. Treat missing `prompt_delivery` as unknown. For `target_changed`,
`target_closed` or `status_unavailable` never act on a replacement.

## Rejected launches

`discard-agent --request TEXT` checks the original identity and unchanged
dispatch state. A version-two receipt must match the saved launch, server
and request digest. Look for `rejected`, `cancelled` or `failed`, process
`not_started` or `exited`, disposition `closed` and no pending cleanup or
submission. Git resources may remain. A legacy `launch_rejected` needs a
structured rejection retaining no resources.

Discard keeps the old configuration. Correct the cause, such as unsupported
effort, in a new `agent` request. Standalone `@yinz/agent` callers need a
new behavior identity. Nothing relaunches automatically.

## Unusable evidence and stopped failures

With the user’s request, recover a completed worker’s missing evidence via
`continue-agent --request TEXT --input-file FILE` with `taskId` in the file.
Ask the original conversation to submit its existing
findings. Reuse the same request after interruption. A missing, replaced or
cleaned-up conversation blocks continuation.

To abandon unusable work, inspect the response and checkout. With the user's
request run `discard-agent --request TEXT`. The behavior checks identity,
unchanged lifecycle state and the [discard basis](../../../../docs/ISSUE_LIFECYCLE.md#discard-bases).

- **Terminal failure.** The child rechecks the original submission for an
  acknowledged `failed` or structured `not_sent` preparation failure, then
  verifies fresh idle status. Wait for `clearing_draft` and `pending_submission`
  to drain. Inspect any draft or marker before reusing the composer.
- **Completed worker.** The child checks that the original pane is listed
  and idle. A missing pane may have moved sessions or outlived its server.
  If the behavior cannot observe it, check every session and any orphaned
  pty-host supervisors. Only after confirming process exit may you add
  `{"confirmedStopped":true}` via `--input-file`. This flag cannot override
  a running observation.

Discard records the reason and fences submissions. It leaves lifecycle state,
processes, panes and Git changes intact. Inspect them before assigning new work.

## Interrupted imports and cleanup

If a transition persisted before the task completion write, `resume-agent`
validates the result and reconciles the task without duplicating the transition
or event. Do this even if requirements changed, then `refresh`. Unapplied
evidence and implementation reports still need current requirements.

Cleanup follows durable import. Use `drive` or `resume-agent` to retry only
cleanup. For `retry_cleanup` inspect `cleanupRefusal`. Busy status, background
work, an unresolved accepted turn and in-flight prompt or control writes can
clear. A changed conversation or latest submission needs inspection.

Cleanup can discard an unconsumed draft. `unconsumed_input` never blocks it.
A busy retry may close the pane after someone typed into it. The provider
conversation survives. Failed, blocked and superseded panes remain visible.

## Rollback and restart

Only the user's explicit request authorizes [rollback or restart](../SKILL.md#explicit-rollback-or-restart).
It can supersede running or uncertain work without a terminal result.
Inspect and stop surviving workers before replacements edit the checkout.
Changing assignments leaves processes and any rebase untouched.

- `rollback` keeps earlier evidence and invalidates decisions from the chosen
  step onward. Prerequisites still apply. Changed requirements use `triage`.
  The merge lock protects receipt checks. A landed merge survives rollback.
  Subsequent edits need fresh review and authorization.
- `restart-agent` needs the current `taskId`, role, request and agent settings.
  Select a running session. Omitted optional settings use provider defaults.
  Identical inputs resume the replacement. Another restart targets its new ID.

On `Rollback is incomplete` inspect `recovery` in `status`. `drive` and
`resume-rollback` finish saved intent first. `resume-rollback --no-drive`
stops before further driving but still resumes a saved restart replacement.
A new explicit rollback can supersede unfinished intent. `recovery-<id>` and
`agent-task-<id>` preserve history.

## Review and verification failures

Use the [authorization rules](../SKILL.md#review-and-authorization) for plan
blockers, finding choices and automatic repair limits. Show remaining risk and
prior attempts. Never reuse standing instructions as a fresh selection.

- Resume interrupted UX and repair assignments by original submission.
  `restart-agent` for `implement_review_fixes` preserves selection. Legacy
  `plan_review_fixes` cannot restart. If eligible, discard it on request and
  run `drive`. Let the reviewer correct unsupported delta comparisons.
- A [parallel UX review](../../../../docs/ISSUE_LIFECYCLE.md#parallel-reviews)
  becomes recoverable once it is the current task. Resolve a blocked technical
  review first, then `drive`. Discarding the technical task keeps the UX review.
  Rollback, restart, `repair` and `refresh` supersede it.
- A new technical review clears UX. Rollback to `review_code` clears both
  reviews. `review_ux` retains matching technical evidence and HEAD but clears
  downstream gates. `ready` retains both reviews and same-commit verification.
- For a [pre-review conflict](../../../../docs/ISSUE_LIFECYCLE.md#pre-review-conflict-check)
  read both commits, JSON-quoted paths (`\u003b` means semicolon) and any
  omitted count. No reviewer or check has run. `repair` without input probes
  again. Each confirmed conflict gets a new repair ID even at unchanged HEAD.
  If clear, `drive`. Without conflict or recorded failure `repair` needs a reason.
  A disabled or unavailable probe allows review. Fix invalid settings first.
- For failed verification read the checklist and logs. `repair` passes
  `lastFailure` to the implementer. Add `reason` only for missing context.
  Resolve conflicts on local `main`. Baselines run before rebase, so check
  whether `main` already fixes a failure outside the diff.
- For a moved branch, dirty checkout or changed HEAD, inspect before restoring
  the reviewed commit or repairing. Only an environment failure permits an
  explicit `verify` retry on the same commit. Empty or cancelled checks cannot
  pass. Investigate and fix flakes and timeouts in this branch.
- Let `drive` compare the repair with reviewed changes. A proven clean replay
  retains reviews. Verification and CI fixes get technical and UX delta review.
  Conflict resolutions need review. Expect full review if Git cannot prove
  the replay. Verify and authorize the repaired commit again.

For space or sync delays use a short private `YINZ_TEST_TMPDIR` outside Git
worktrees. Set `TMPDIR` there for other fixtures. A tmpfs such as
`/dev/shm/yz-<uid>` needs mode 0700 and several GiB free. Bubblewrap repository
fixtures fall back to `/tmp` under reserved paths such as `/dev` or `/run`.

## Adoption failures

After preflight `adopt` finds an unfinished issue by the branch marker in
its note. Retry with the same command. To correct requirements edit Agenda
first, then `refresh --no-drive`. Plain `refresh` starts planning.

| Problem | Recovery |
| --- | --- |
| Invalid checks or plan | Correct `plan` and repeat `adopt`. |
| Dirty worktree or changed commit during adoption | Commit intended changes and repeat `adopt`. |
| Adopted work changed before review | Commit intended changes. On request roll back to `review_code`, then `drive`. |
| Changed requirements after adoption | `refresh --no-drive`, then `adopt --item ID` with the updated record. |
| Different record already adopted | `drive` keeps it. To replace it, roll back on request to `plan` and repeat `adopt` before driving. |
| Issue already has a plan | Run `drive`. |

To restore skipped stages, roll back on request to `review_plan` to review
the recorded plan or `plan` to redraft. Both require approval and implementation.

## Integration failures

Merges land in [queue order](../../../../docs/ISSUE_LIFECYCLE.md#parallel-development-and-serialized-integration).
stderr names the merges ahead. A restart after the merge ahead fails is
normal and needs no repair or new authorization. Never remove another
process's lock or place, or move `main` manually. After cancellation during
the probe or a wait, inspect the attempt and retry it explicitly with `merge`.

A detached issue worktree is testing on the merge ahead. Leave it alone while
its merge runs. If that merge was killed, the next merge or receipt check
returns a clean worktree to its branch at the reviewed commit. It leaves
changes and unfinished rebases for you to inspect.

- **Probe conflict.** Read the receipt or handoff for both commits, escaped
  paths and omitted count. No CI log exists. The branch stays clean. Run
  `repair` without input to give the implementer the recorded conflict.
- **Gate failure.** Show the attempt summary, failed phases or tests and log
  path. Read `ci-check.log` or `focused-check-<n>.log`. `repair` passes the
  summary and log to the worker. Investigate recurring failures in
  `mergeFailures` and the receipt's `previousAttempts`.
- **Interrupted integration.** Even a clean probe can precede a failed rebase.
  Inspect Git, the exact run and [merge evidence](../../../../docs/ISSUE_LIFECYCLE.md#merge-gate-evidence)
  to determine what landed. Resolve conflicts in the retained checkout.
  Never silently abort a rebase, discard changes, delete branches or force
  a merge.

[Review and verify repairs](#review-and-verification-failures) before retry.
Keep the plan's gate. A full CI waiver needs an explicit request for this
merge recorded in `skipCiRequest`.

## Close-out failures

Inspect `closeout.git`, `gitResult`, `pane` and `failure` in `status`.
Local changes or unmerged commits keep the checkout and pane open.
Fix the cause, then run `resume-closeout` to reuse saved Git progress and
the requesting pane's reference. If the request lacked a reference, run
`closeout` from the pane to close. See [close-out](../../../../docs/ISSUE_LIFECYCLE.md#optional-resource-close-out).

## Completion and stale-run diagnostics

`status` reports `workerObservation`, `diagnostics` and `taskRecovery`.
The recommended `command` rechecks eligibility. Inspect `taskId`, `role`,
`lastError`, `requiresUserRequest` and `alternatives`. Replace request
placeholders only with the user's actual words. `discard.conditions` explains
each basis. `eligible: "unverified"` needs fresh observation.

| `taskRecovery.kind` | Action |
| --- | --- |
| `none` | Follow the current handoff. |
| `finish_rollback` | Check surviving workers and [finish saved intent](#rollback-and-restart). |
| `finish_discard` | `drive` completes the saved discard. |
| `retry_cleanup` | Inspect the guard and retry [cleanup](#interrupted-imports-and-cleanup). |
| `resume` | `drive` observes the original task without resending. |
| `discard` | For proven rejection or failure use `discard-agent` on request. |
| `continue_or_discard` | On request seek missing evidence from the original completed worker or discard it. Cleanup prevents continuation. |
| `continuation_unsent` | Repeat `continue-agent` with the same request. `drive` cannot deliver it. |
| `interrupted` | Observe the original submission. If terminally interrupted, restart or roll back only on request. |
| `dialog` | Resolve the dialog in the pane, then `drive`. |
| `inspect` | Inspect identity and records before choosing recovery. |

- `completion_unreconciled` with accepted evidence lets `drive` or
  `resume-agent` validate and import without repeating work.
  `evidence_waiting_for_completion` and `background_work` still require
  [observation](#stuck-drive-or-reported-completion). EOF and closure alone
  cannot prove completion.
- For `worker_identity_mismatch` or `evidence_identity_mismatch` compare the
  original assignment, child and receipt. Never import mismatched results.
  For `child_state_missing` inspect the original launch. If dispatch stopped
  before initialization, `resume-agent` initializes the same task under lock
  with its saved configuration and prompt.
- For `workflow_running_after_issue_done` inspect the named run using
  `swamp workflow history get RUN_ID --json` in the control store. Check
  controller liveness separately. Leave historical status intact.
  `workflow_history_unavailable` means the history query failed. Neither
  elapsed time nor run status proves the controller stopped.
