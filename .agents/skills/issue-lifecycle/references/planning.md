# Planning standards

Read the issue and user instructions. Check enough source to confirm feasibility.
Keep the draft to three parts.

- **Desired outcome** (`summary`) states the observable result in one sentence.
- **Required constraints** (`constraints`) lists only limits the solution must
  respect. Use `[]` when there are none.
- **Implementation steps** (`steps`) gives a few short actions in order, each
  with a unique `id` and a one-line `description`.

Leave design details to implementation. Omit investigation logs, file lists,
risks, assumptions and testing prose.

## One correctness pass

The `review_plan` worker checks the draft against the issue and relevant source.
Correct errors and missing constraints directly in `revisedPlan`. Keep sound
text and step IDs unchanged. Use `findings: []` unless a correctness problem
needs a decision. Give each blocker a unique ID, severity (medium, high or
critical), affected requirement, failure mechanism, consequence and source
evidence. Omit `resolution`. The controller records dispositions separately.
In a repeated pass, reuse the ID of a concern an earlier review raised. Raise one
the controller already disposed of only with `reopening: {rationale, evidence}`
that cites new evidence.

Both workers submit the assigned template with `submit_evidence.py` and confirm
the receipt. Use `--status` if interrupted. Correct rejected submissions in
place. Follow saved instructions for older assignments.

## Check policy

The reviewer supplies focused `checks` separately. Give each a short `id`,
a `command` argv array run without a shell and `covers` naming final step IDs.
Follow AGENTS.md and the [command rules](../../../../docs/ISSUE_LIFECYCLE.md#check-command-rules).

## Review repair continuity

[Repair instructions](review.md#review-repair-continuity) apply after implementation.
