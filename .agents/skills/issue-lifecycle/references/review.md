# Shared review standards

Follow the saved assignment and its evidence template. For plan review use
[planning standards](planning.md). For implementation review, inspect the
committed change and affected callers against the issue, including any
deferred plan findings. Apply the relevant [Yinz dimensions](dimensions.md).

## Implementation review ownership

- **Technical review** checks behavior independently of plan compliance.
  Trace failure and cleanup paths, state, ownership, concurrency and platform
  effects. Look for missing coverage and assertions that can pass with broken
  behavior. Account for each plan step once and justify deviations.
- **UX review** independently traces affected users and tasks through discovery,
  repeat use, waiting, failure, cancellation and recovery. Check relevant UI,
  focus, CLI feedback, help, defaults, responsiveness, compatibility and loss
  of work. Exercise representative interactions where practical. Distinguish
  observations from source-based conclusions.
- Always submit a UX `assessment` for `review_ux`. Give `impact` (`material` or
  `no_material_impact`), a reasoned `summary`, nonempty `assessedPaths` naming
  tasks and source locations, and `limitations` (possibly empty). Explain a
  no-impact judgment even if no UI files changed.

Both reviewers may work in the same checkout at once. Leave tracked files,
HEAD and the branch unchanged. Judge your role independently, without waiting
for or reading the other review.

Group variants of one root cause. Each finding needs a trigger in `mechanism`,
a consequence in `description` and concrete source locations or observed
behavior in `evidence`. For UX identify the affected user and interaction.
Reserve low for optional improvements and medium for demonstrated defects.
High and critical findings must identify the affected `requirement`, failure
mechanism and supporting source evidence. Omit speculation and unrelated work.
Report no findings when warranted.

Leave `resolution` unset for new or persistent defects. Put a proposed fix in
`description`. Workers report evidence and disagreements. The controller
[adjudicates plan findings and records user decisions](../SKILL.md#review-and-authorization).
Only the user can accept unresolved risk, including deferring plan findings.

Submit through the assignment's `submit_evidence.py` command and confirm the
receipt. After interruption use `--status`. Correct rejected evidence from
the same investigation. Older assignments use their saved submission commands.
Workers may submit and inspect only their own evidence. Chat cannot replace it.

## Durable implementation review continuity (assignment contract 2)

Follow the saved `continuity` and schema. Contract 2 embeds packets and base64
diffs. Contract 3 supplies `packet.json`, `snapshot.json` (for `sourceRef`),
`baseline.json` and available diffs. Read the packet and evidence template.

A full review (`scope.kind` is `full` or absent) covers the entire feature
from the captured merge base to reviewed HEAD. Inspect `feature.diff`, prior
reviews and referenced failures. The technical and UX pair keeps the same
baseline when local main moves. A clean replay may supply a reviewed prefix
in `baseline.replay`. Missing prior objects disable delta and reuse assistance.
Missing required current objects block dispatch.

Preserve each finding's `{issue, role, reviewFingerprint, findingId}` origin.
Matching IDs in different roles stay separate. Cross-role links cannot satisfy
the other role's obligations. Include `affectedPaths`, evidence and relevant
`checkIds` for new findings. Empty check IDs may indicate a coverage gap.

Return one `priorFindings` outcome with rationale and evidence for each prior
unresolved finding of your role. Use the prefilled obligations where provided.

- `persists` also needs the same finding and origin in `findings`, unresolved.
  Preserve the original trigger and consequence. Ignored findings still count.
  A full review needs fresh decisions. A delta keeps a prior ignore only if
  the concern is unchanged, with no reopening or increase in severity.
- `verified_fixed` requires checking the actual fix. Neither omission nor a
  repair worker's `addressed` claim establishes closure.
- `reopened` requires new evidence and `reopening: {rationale, evidence}`
  explaining why the earlier disposition or verified fix no longer holds.

### Delta re-review

When `scope.kind` is `delta`, review `delta.diff` from the assigned `scope.base`
to HEAD, including repairs after failed verification or CI. Verify prior
obligations and direct regressions. Use `snapshot.json` and `feature.diff`
for context as needed. Keep prefilled step statuses unless the repair changes
them. A rollback to `review_code` or `review_ux` requests a full review.

For each new or reopened regression cite the causal edit and evidence.
`bounded-review` assignments require a `comparison`.

- `path` must appear in both `scope.paths` and `affectedPaths`.
- Show the same trigger working at `scope.base` (`before`) and failing at HEAD
  (`after`). Cite evidence for both.
- Quote the requirement verbatim from the issue title or note in `issueQuote`,
  or show the behavior at the feature merge base in `original`.

Record only checks actually performed. For reused `advisoryEvidence` preserve
the original task, commit, requirements, argv, cwd, result, output reference,
files, tests and environment. Justify applicability to the current commit,
including callers, dependencies, build settings and prerequisites. Patch
identity alone cannot establish this. Missing logs, unknown dependencies,
dirty runs, failures and flakes preclude passing reuse. Advisory results never
replace verification or CI.

## Review repair continuity

The selected findings, evidence and user's request authorize the repair scope.
Preserve ignored findings and unaffected decisions. Test the trigger and direct
effects. Commit on the existing feature branch. Return one `responses` entry
per selection with `addressed`, `disputed` or `unresolved`, rationale, affected
paths, evidence and relevant check IDs. Report broader work as `unresolved`.
The worker cannot expand scope or close findings.

For coverage gaps add [focused checks](planning.md#check-policy) with fresh
IDs and `covers` naming repaired findings or plan steps. Verification runs
them after approved plan checks. A legacy repair plan provides guidance.
Its checks join verification only if approved. Both review roles independently
assess the repair delta.
