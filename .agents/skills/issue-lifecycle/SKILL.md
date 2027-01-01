---
name: issue-lifecycle
description: >
    Start or resume a Yinz Agenda issue in Swamp, review or revise its plan,
    adopt committed work for review, or verify, merge and complete it locally.
---

# Yinz issue lifecycle

Use Agenda for requirements, Swamp for evidence and local Git for work.
Use visible Yinz pane workers. Never replace them with inline work or direct
evidence calls. PRs, remote Git, deployment and messages to others need
separate instructions.

## Identity and setup

Use one [control checkout](../../../docs/ISSUE_LIFECYCLE.md#one-control-checkout)
and its `scripts/issue-lifecycle` launcher throughout. Pass `--control` if using
another copy. Never split stores, reset history or edit Swamp records by hand.
The vault's `default/AGENDA_WORKSPACE` selects the workspace. `--workspace`
only checks it. Read the Agenda item first. Set `control` to the control
checkout and `item` to the Agenda ID. Run `start` once for new issues.
Check `status` before resuming.

```sh
launcher="$control/scripts/issue-lifecycle"
"$launcher" --item "$item" start    # new issue
"$launcher" --item "$item" status   # existing issue
"$launcher" --item "$item" drive
```

- From the control checkout on `main`, or anywhere with `--new-worktree`, `start` creates or adopts
  `.worktrees/issue-<item>` in the primary checkout on branch `issue-<item>`.
  From a feature worktree it claims that worktree. Detached HEADs and other
  issues' claims block start. Retries keep the saved origin.
- Use `--item ID` except when `adopt` creates an issue. Pass JSON via an
  issue-specific `--input-file`. Pass user decisions as quoted data with
  `--request` or `--request-file -`. Never interpolate issue text into shell code.
- Check [worker defaults](../../../docs/ISSUE_LIFECYCLE.md#worker-defaults-and-issue-overrides).
  Override `agent` at start if needed. With saved settings, run `drive` from
  the control pane. Carry its full `YINZ_PANE_REF` across retries. Outside Yinz supply `agent.session` and matching
  `control.session` and `control.paneId`. An explicit `agent.kind` replaces
  provider settings. Pending workers keep their settings and submissions.

## Adopt an existing worktree

Adopt only at the user's request to put finished work through the lifecycle.
Inspect `git status`, `git log main..HEAD` and `git diff main...HEAD`.
Commit only changes that belong to the work. Clarify doubtful ownership.
Use `start` for unfinished work.

Adoption authorizes issue creation and recorded checks. It skips planning,
plan review and implementation. Merge needs separate approval. Base the
record on the diff. State requirements in `note` and cover all changes in
`steps`. Dates in `title` can schedule the issue.

```json
{"title": "...", "note": "...",
 "plan": {"summary": "...", "testingStrategy": "...",
          "steps": [{"id": "fix", "description": "...", "files": ["..."]}],
          "checks": [{"id": "check", "command": ["..."], "covers": ["fix"]}]}}
```

```sh
"$launcher" adopt --worktree "$worktree" --request "$request" --input-file "$record"
```

For a pending issue add `--item ID` and omit `title` and `note`.
Follow the [check policy](references/planning.md#check-policy).
After [adoption failure](references/recovery.md#adoption-failures),
fix the cause and retry the same command.

## Drive and resume

Run `drive` to the next decision. It resumes pending rollback, assignments,
imports and cleanup first. It refreshes changed requirements before approval.
After approval or a reserved revision, explain what refresh would invalidate
and follow [recovery](references/recovery.md#inspect-the-blocker).

| Phase | What happens |
| --- | --- |
| `triaging`, `classified` | Finish any saved triage task and enter planning. |
| `planning` | Draft the plan. One reviewer corrects it and selects checks. |
| `approved` | Prepare the claimed worktree and branch. |
| `implementing` | Commit, probe for conflicts, run technical and UX reviews in parallel, handle findings and verify. Adopted commits enter review directly. |
| `ready` | Wait in the merge queue, rebase, run the authorized gate and fast-forward local `main`. |
| `merged` | Record the outcome, file follow-ups and close the Agenda item. |
| `done` | Present completion. Clean up only on request. |

Plan and review decisions, `ready`, `adopt`, `implement`, `repair`, `refresh`,
`resume-rollback` and `merge` continue with `drive` unless given `--no-drive`.
Only `ready` and `drive` start an authorized merge automatically, once,
unless given `--no-merge`. Allow hours for CI. Run long controller commands
in the background and wait for exit. Workers run checks in the foreground.

Read progress on stderr and the handoff JSON on stdout. Present the issue,
plan version or commit, evidence, decision and `Next:` command. Bind decisions
to the presented `--handoff ID`. Reuse explicit authorization within scope.

| Handoff decision | Controller action |
| --- | --- |
| `approve_plan` | Show the corrected plan, checks and blockers. Record explicit approval with `approve --handoff ID --request TEXT`. |
| `authorize_plan_revision` | For a legacy detailed plan, `drive --handoff ID --request TEXT` authorizes one requested revision. |
| `prepare_worktree` | After cleanup or on a legacy issue, pass the selected `worktree` and `branch` to `implement`. |
| `address_review_findings` | Present both reviews together. Record the user's choices with `decide-review --handoff ID --request TEXT` and selection flags. |
| `approve_review_fixes` | Legacy only. Use `drive` for direct repair or `approve-review-fixes --handoff ID --request TEXT` for explicit approval of a saved repair plan. |
| `authorize_merge` | Show the change, reviews and verification checklist. Record explicit permission for this commit with `ready --handoff ID --request TEXT`. |
| `integrate` | If the launcher stopped here, inspect any existing attempt before running `merge`. It never retries an attempt automatically. |
| `summarize` | After outcome rollback, compare the receipt to requirements. Submit `outcomeMet: true` and `summary` with `summarize` only if met. Otherwise keep Agenda open. |
| `authorize_closeout` | Legacy offer. Run `closeout` from the requesting pane only when the user asks for cleanup. |
| `resume_closeout` | Run `resume-closeout` to finish the saved operation. |
| `complete` | Report the result and any cleanup. On request, run `closeout` from the pane to close. |
| `blocked` | Read `status` and follow [blocker routing](#blocker-routing). |

## Review and authorization

### Plan

Show [outcome, constraints and steps](references/planning.md)
and list checks separately. Approval authorizes those checks. Inspect
the source for blockers at either planning handoff.

- `adjudicate-plan --handoff ID --input-file FILE` records `dispositions`.
  Give each `findingId`, `disposition` (`resolved`, `rejected` or `downgraded`),
  `rationale` and supporting `evidence`. A downgrade needs a lower `severity`.
  Show dispositions with the updated handoff.
- Only the user may defer unresolved blockers. Add `--ignore review_plan/ID`
  to `approve` for each, or `--ignore-remaining` for all. Implementation and
  both full reviews revisit them. For a correction, roll back to `review_plan`
  with the user's direction.

### Implementation

Separate visible [technical and UX reviewers](references/review.md)
apply the [review dimensions](references/dimensions.md) to the same commit or
proven clean replay. They [run in parallel](../../../docs/ISSUE_LIFECYCLE.md#parallel-reviews)
in two panes, and the technical result is imported first. Present assessed UX paths and limits. For each pending
finding show role, ID, severity, evidence, proposed fix and previous attempts.

- Medium and higher findings need a decision. Pass `--repair ROLE/ID` or
  `--ignore ROLE/ID` per choice (`review_code` or `review_ux`).
  `--ignore-remaining` accepts all other blockers. Ignored findings stay
  unresolved. Low findings become follow-ups unless selected for repair.
- One worker repairs selected findings directly. Both roles review the delta,
  including after verification or CI fixes. Unchanged ignored concerns retain
  their decisions on delta review. Roll back to `review_code` or `review_ux`
  for a full review.
- Only a standing user instruction enables `drive --auto-repair --request TEXT`
  for all blocking findings on the current or next approved plan. It permits
  three automatic rounds (two for older requests without `maxRounds`).
  `drive --no-auto-repair` withdraws it. Renewal never resets the count.
  Changed requirements, approved plan replacement or rollback need a fresh
  instruction. Stop when a finding reopens or persists after a disputed or
  unresolved repair. Further rounds need explicit selection.

### Verification and merge

Follow [repository policy](../../../AGENTS.md#build-and-test).
Isolate builds. From the issue worktree run expensive commands through
`"$control/scripts/issue-lifecycle-resource" -- COMMAND ARGS`.
If the sandbox blocks the wrapper or its locks, [run the command directly](../../../docs/ISSUE_LIFECYCLE.md#resource-scheduling).
Record only the underlying argv. Fix flakes and failures in this branch.
[Verification](../../../docs/ISSUE_LIFECYCLE.md#deterministic-verification)
runs approved checks at the reviewed commit. Reviewer checks are advisory.

- If explicit merge sign-off accepts remaining findings, record that acceptance
  via `decide-review` before verification. Reuse the authorization with `ready`
  after checks pass on that commit. Plan approval never authorizes merge.
- Default to `cargo x ci check` after rebase. Only on explicit user direction,
  pass `{"focusedChecks":true}` at approval or adoption to omit baselines and
  repeat approved checks at merge. Record the request. Use
  `--skip-ci-request TEXT` only for an explicit waiver for this merge.
  Never combine the two.
- Outside integration a clean replay retains reviews but needs fresh
  verification and merge authorization. Conflict resolutions need review.
  For guarded legacy landings follow the [bootstrap procedure](../../../docs/ISSUE_LIFECYCLE.md#legacy-scoped-merge-bootstrap).

## Blocker routing

Read `taskRecovery` in `status` first. Its suggested command rechecks eligibility.
Explain the cause and next step. If `drive` keeps waiting or the user reports
completion, [inspect the receipt and pane](references/recovery.md#stuck-drive-or-reported-completion)
before answering. Never steer or close a worker to force completion.

- [Timeout or unresolved task](references/recovery.md#unresolved-tasks),
  [dialog or missing hooks](references/recovery.md#dialogs-hooks-and-sessions),
  [uncertain delivery](references/recovery.md#uncertain-delivery),
  [rejected launch](references/recovery.md#rejected-launches).
- [Unusable evidence](references/recovery.md#unusable-evidence-and-stopped-failures),
  [interrupted import or cleanup](references/recovery.md#interrupted-imports-and-cleanup).
  Workers submit only their own [typed evidence](../../../docs/ISSUE_LIFECYCLE.md#typed-evidence-submissions).
  Chat cannot replace a receipt. Use `accept-submission` only with explicit
  user authorization. See [eligibility](../../../docs/ISSUE_LIFECYCLE.md#acceptance-and-import).
- [Review, conflict or failed verification](references/recovery.md#review-and-verification-failures),
  [integration](references/recovery.md#integration-failures),
  [close-out](references/recovery.md#close-out-failures).
- [Legacy states](../../../docs/ISSUE_LIFECYCLE.md#legacy-states),
  [oversized records](../../../docs/ISSUE_LIFECYCLE.md#persisted-record-size),
  [other blockers](references/recovery.md#inspect-the-blocker).

## Explicit rollback or restart

An explicit user request can supersede an unresolved task without
successful resume, proof of non-delivery or renewed approval. Inspect and stop
surviving workers before replacements edit the checkout.

- `rollback --request TEXT --input-file FILE` takes `step`. Use `triage` for
  changed requirements, or `plan`, `review_plan`, `approve`, `implement`,
  `review_code`, `review_ux`, `ready`, `merge` or `summarize`. Rollback invalidates
  downstream decisions and can reopen Agenda. Git changes and landed receipts
  survive.
- `restart-agent --request TEXT --input-file FILE` takes the current `taskId`
  and agent settings for the intended running session. Identical inputs
  resume the replacement. Another restart needs its new ID.

Run `drive` afterward. See [interrupted rollback and restart](references/recovery.md#rollback-and-restart)
for saved intent and recovery.
