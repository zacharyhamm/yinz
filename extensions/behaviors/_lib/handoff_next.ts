/**
 * The exact launcher command that follows a handoff. Pure, and it imports only
 * lifecycle.ts, so closeout can use it without an import cycle.
 */
import {
  activeFollowUps,
  AUTO_REPAIR_ROUNDS,
  automaticRepairCount,
  blockingPlanFindings,
  contestedRepairs,
  displayCommand,
  effectivePlanFindings,
  type LifecycleState,
  lifecycleSummary,
  pendingReviewFindings,
  selectableFollowUp,
  stateDigest,
} from "./lifecycle.ts";

/**
 * What a handoff persists of its lifecycle state: the state's canonical digest,
 * which fences decisions, and the few fields its readers display.
 */
export function handoffStateFields(state: LifecycleState) {
  return {
    stateDigest: stateDigest(state),
    lifecycle: lifecycleSummary(state),
  };
}

/**
 * Whether a handoff was written for exactly this lifecycle state. Handoffs saved
 * before compaction embed the whole state instead of its digest.
 */
export function handoffMatchesState(
  handoff: { state?: unknown; stateDigest?: string },
  state: LifecycleState,
): boolean {
  if (handoff.stateDigest !== undefined) {
    return handoff.stateDigest === stateDigest(state);
  }
  return handoff.state !== undefined &&
    JSON.stringify(handoff.state) === JSON.stringify(state);
}

export function nextStep(
  h: {
    id: string;
    decision: string;
    planVersion?: number;
    commit?: string;
  },
  state: LifecycleState,
  bootstrap?: {
    dispatch: string[];
    waiver: string;
  },
  automaticRounds = automaticRepairCount(state),
): string {
  if (bootstrap) {
    const run = displayCommand(bootstrap.dispatch);
    const merge = `${run} merge --no-drive --skip-ci-request ${
      displayCommand([bootstrap.waiver])
    }`;
    switch (h.decision) {
      case "authorize_merge":
        return `Next: ${run} ready --no-merge --handoff ${h.id} --request '<the explicit user merge authorization for ${h.commit}>'`;
      case "integrate":
        return `Next: run ${merge} in the foreground and review the inspection checkpoint from a second pane. After a witnessed merge, run ${run} drive --no-merge`;
      case "blocked":
        return `Next: run ${run} status and inspect the bootstrap diagnostics and retained records`;
      case "summarize":
        return `Next: compare the guarded receipt with the requirements, then run ${run} summarize --input-file - with the corrected outcome JSON`;
    }
  }
  const run = `scripts/issue-lifecycle --item ${state.issue.itemId}`;
  const worktreeInput = `--input-file <{"worktree": "...", "branch": "..."}>`;
  switch (h.decision) {
    case "approve_plan": {
      const blockers = blockingPlanFindings(effectivePlanFindings(state));
      if (blockers.length) {
        const ids = blockers.map((f) => `review_plan/${f.id}`).join(", ");
        return `Next: ${run} adjudicate-plan --handoff ${h.id} --input-file <{"dispositions": [...]}> for supported resolutions. Only if the user explicitly defers ${ids}, run ${run} approve --handoff ${h.id} --request '<their approval and deferral>' --ignore-remaining. If the user wants the plan corrected instead, run ${run} rollback --request '<their direction>' --input-file <{"step": "review_plan"}>, then ${run} drive`;
      }
      return `Next: ${run} approve --handoff ${h.id} --request '<the explicit user approval of plan version ${h.planVersion} and its checks>' (records the approval; drive then continues to the next handoff)`;
    }
    case "authorize_plan_revision": {
      const blocking = state.planReview
        ? blockingPlanFindings(effectivePlanFindings(state)).map((f) =>
          `review_plan/${f.id}`
        )
        : [];
      return `Next: ${run} drive --handoff ${h.id} --request '<the user authorization of exactly one targeted revision>'; or, needing no user input, ${run} adjudicate-plan --handoff ${h.id} --input-file <{"dispositions": [...]}> for evidence-supported dispositions${
        blocking.length
          ? `; or, only if the user decides plan version ${h.planVersion} is sufficient anyway, ${run} approve --handoff ${h.id} --request '<the explicit user approval and decision to defer these findings>' with --ignore <review_plan/id> for each finding the user defers (--ignore-remaining for all), which records them as unresolved for implementation review. Blocking findings: ${
            blocking.join(", ")
          }`
          : ""
      }`;
    }
    case "prepare_worktree":
      if (state.closeout?.authorizedRequest) {
        return `Next: after the user deliberately selects a new worktree, ${run} implement ${worktreeInput}, then ${run} drive`;
      }
      if (state.workerWorktree) {
        return `Next: ${run} implement --input-file <{"worktree": "${state.workerWorktree}", "branch": "<its feature branch>"}>, then ${run} drive`;
      }
      return `Next: ${run} implement ${worktreeInput} (legacy issue without a recorded worker worktree), then ${run} drive`;
    case "address_review_findings": {
      // Findings the user already ignored, directly or carried, need no choice.
      const pending = pendingReviewFindings(state);
      const remaining = AUTO_REPAIR_ROUNDS - automaticRounds;
      const findings = pending.map((f) => `${f.role}/${f.findingId}`);
      // Only follow-ups in the current reviews are valid --repair selections.
      const followUps = activeFollowUps(state).filter((f) =>
        selectableFollowUp(state, f)
      ).map((f) => `${f.finding.role}/${f.finding.findingId}`);
      return `Next: ${run} decide-review --handoff ${h.id} --request '<the user direction>' with --repair <role/id> and --ignore <role/id> for each finding the user chose (--ignore-remaining when the user ignores all others); selected repairs go straight to a repair worker. Findings: ${
        findings.join(", ") || "none"
      }${
        followUps.length
          ? `. Follow-ups (deferred unless selected): ${followUps.join(", ")}`
          : ""
      }.${
        remaining <= 0 || pending.some((f) => f.finding.reopening) ||
          contestedRepairs(state).length
          ? " Explicit selection is required."
          : ` For up to ${remaining} more automatic round${
            remaining === 1 ? "" : "s"
          }, ${run} drive --auto-repair --request '<the standing user instruction to repair every blocking finding>'`
      }`;
    }
    case "approve_review_fixes":
      return `Next: ${run} drive (dispatches the repair worker; legacy plan approval is no longer required), or ${run} approve-review-fixes --handoff ${h.id} --request '<the user approval of this repair plan>' to keep the saved plan as guidance`;
    case "authorize_merge":
      return `Next: ${run} ready --handoff ${h.id} --request '<the explicit user merge authorization for ${h.commit}>' ${
        state.approval?.focusedChecks
          ? "(merge then rebases, reruns the approved focused checks and fast-forwards main)"
          : "(merge then rebases, runs the full CI gate and fast-forwards main; add --skip-ci-request '<the explicit user waiver>' only if the user waived CI for this merge)"
      }`;
    case "integrate":
      return state.attempt
        ? `Next: inspect merge attempt ${state.attempt.id} (an existing attempt is never re-run automatically), then ${run} merge`
        : `Next: ${run} merge, in the background or with a timeout of several hours (only ready and drive run merge automatically, unless --no-merge; other chained commands stop at this handoff; an existing attempt is never re-run automatically)`;
    case "summarize":
      return `Next: compare the receipt with the requirements, then ${run} summarize --input-file <{"outcomeMet": true, "summary": "..."}>; if the outcome is unmet, keep the Agenda item open and explain the remaining work`;
    case "authorize_closeout":
      return `Next: if the user asked for cleanup, run ${run} closeout from the requesting pane. Otherwise present the completed result.`;
    case "resume_closeout":
      return `Next: from a surviving pane, ${run} resume-closeout`;
    case "complete":
      return "Next: None; present the completed result";
    case "blocked":
    default:
      return `Next: run ${run} status and follow taskRecovery, then the matching recovery section`;
  }
}
