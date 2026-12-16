/** Pure resolution of handoff-bound human decisions into strict transition inputs. */
import { z } from "npm:zod@4.6.7";
import {
  ActionSchemas,
  activeReviewFix,
  AdjudicationSchema,
  blockingPlanFindings,
  blockingReviewFindings,
  codeReviewFingerprint,
  effectivePlanFindings,
  type LifecycleState,
  reviewFingerprint,
  UserRequestSchema,
} from "./lifecycle.ts";
import type { Handoff } from "./issue_driver.ts";
import { handoffMatchesState } from "./handoff_next.ts";

const HandoffId = z.uuid();
const Fingerprint = z.string().regex(/^[0-9a-f]{64}$/);
const Commit = z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/);
const Refs = ActionSchemas.decide_review.shape.repair;

/**
 * Method inputs. Each takes the exact handoff id, or the legacy explicit
 * values that bind as they always have. `.strip()` because Swamp merges
 * globals into method arguments.
 */
export const DecisionInputSchemas = {
  approve: z.object({
    handoffId: HandoffId.optional(),
    planVersion: z.number().int().positive().optional(), // legacy
    request: UserRequestSchema,
    focusedChecks: z.literal(true).optional(),
    // Plan finding IDs the user explicitly defers, unresolved, to implementation review.
    ignore: z.array(z.string().trim().min(1)).default([]),
    ignoreRemaining: z.boolean().default(false),
  }).strip(),
  adjudicate_plan: z.object({
    handoffId: HandoffId.optional(),
    planVersion: z.number().int().positive().optional(), // legacy
    reviewFingerprint: Fingerprint.optional(), // legacy
    dispositions: AdjudicationSchema.shape.dispositions,
  }).strip(),
  decide_review: z.object({
    handoffId: HandoffId.optional(),
    id: z.uuid().optional(), // legacy alias of handoffId
    reviewFingerprint: Fingerprint.optional(), // legacy
    request: UserRequestSchema,
    repair: Refs.default([]),
    ignore: Refs.default([]),
    ignoreRemaining: z.boolean().default(false),
  }).strip(),
  approve_review_fixes: z.object({
    handoffId: HandoffId,
    id: z.uuid().optional(), // legacy; derived from the active repair
    request: UserRequestSchema,
  }).strip(),
  ready: z.object({
    handoffId: HandoffId.optional(),
    commit: Commit.optional(), // legacy
    mergeRequest: z.string().trim().min(1),
  }).strip(),
} as const;
export type DecisionAction = keyof typeof DecisionInputSchemas;

export function isDecisionAction(action: string): action is DecisionAction {
  return Object.hasOwn(DecisionInputSchemas, action);
}

/** The single currency check for every handoff-bound decision. */
export function assertCurrentHandoff(
  handoff: Handoff | undefined,
  state: LifecycleState,
  handoffId: string,
  decisions: readonly Handoff["decision"][],
): Handoff {
  if (
    !handoff || handoff.id !== handoffId || handoff.status !== "current" ||
    !decisions.includes(handoff.decision) ||
    !handoffMatchesState(handoff, state)
  ) {
    throw new Error(
      `Decision handoff is stale: ${handoffId} is not the current ${
        decisions.join(" or ")
      } handoff for this lifecycle state; run drive and present its new handoff`,
    );
  }
  return handoff;
}

/** A value derived from the current handoff or state; any explicit value must equal it. */
function derived<T>(field: string, given: T | undefined, value: T | undefined) {
  if (value === undefined) {
    throw new Error(`The current handoff records no ${field}`);
  }
  if (given !== undefined && given !== value) {
    throw new Error(
      `${field} ${String(given)} does not match the current ${
        String(value)
      }; the decision is stale`,
    );
  }
  return value;
}

/**
 * Returns arguments for the strict ActionSchemas[action]. `readHandoff` parses
 * lazily, so legacy inputs never depend on the handoff resource.
 */
export function resolveDecisionArgs(
  action: DecisionAction,
  raw: unknown,
  state: LifecycleState,
  readHandoff: () => Handoff | undefined,
): unknown {
  switch (action) {
    case "approve": {
      const a = DecisionInputSchemas.approve.parse(raw);
      const deferring = a.ignore.length > 0 || a.ignoreRemaining;
      if (!a.handoffId) {
        if (a.focusedChecks) {
          throw new Error(
            "Focused checks require the current plan approval handoff",
          );
        }
        if (deferring) {
          throw new Error(
            "Deferring plan findings requires handoffId: the user's decision binds to the exact presented handoff",
          );
        }
        if (a.planVersion === undefined) {
          throw new Error(
            "approve requires handoffId (or the legacy planVersion)",
          );
        }
        return { planVersion: a.planVersion, request: a.request };
      }
      const blocking = state.planReview
        ? blockingPlanFindings(effectivePlanFindings(state))
        : [];
      // A user may decide a plan is sufficient at either plan handoff.
      const h = assertCurrentHandoff(
        readHandoff(),
        state,
        a.handoffId,
        deferring || blocking.length
          ? ["approve_plan", "authorize_plan_revision"]
          : ["approve_plan"],
      );
      if (!deferring && blocking.length) {
        throw new Error(
          `Plan version ${h.planVersion} has unresolved blocking findings (${
            blocking.map((f) => `review_plan/${f.id}`).join(", ")
          }). Approving it anyway needs the user's explicit decision to defer them: add --ignore review_plan/<id> for each finding the user accepts (or --ignore-remaining), or authorize a revision instead`,
        );
      }
      const planVersion = derived("planVersion", a.planVersion, h.planVersion);
      const fingerprint = reviewFingerprint(state);
      if (h.reviewFingerprint !== fingerprint) {
        throw new Error("Plan review changed; the approval handoff is stale");
      }
      const approval = {
        planVersion,
        request: a.request,
        ...(a.focusedChecks ? { focusedChecks: true } : {}),
      };
      if (!deferring) return approval;
      const findingIds = [...a.ignore];
      if (a.ignoreRemaining) {
        for (const f of blocking) {
          if (!findingIds.includes(f.id)) findingIds.push(f.id);
        }
      }
      if (!findingIds.length) {
        throw new Error(
          "--ignore-remaining found no unresolved blocking plan findings to defer; approve without it",
        );
      }
      return {
        ...approval,
        deferFindings: {
          handoffId: h.id,
          reviewFingerprint: fingerprint,
          findingIds,
        },
      };
    }
    case "adjudicate_plan": {
      const a = DecisionInputSchemas.adjudicate_plan.parse(raw);
      if (!a.handoffId) {
        if (a.planVersion === undefined || a.reviewFingerprint === undefined) {
          throw new Error(
            "adjudicate-plan requires handoffId (or the legacy planVersion and reviewFingerprint)",
          );
        }
        return {
          planVersion: a.planVersion,
          reviewFingerprint: a.reviewFingerprint,
          dispositions: a.dispositions,
        };
      }
      const h = assertCurrentHandoff(readHandoff(), state, a.handoffId, [
        "authorize_plan_revision",
        "approve_plan",
      ]);
      return {
        planVersion: derived("planVersion", a.planVersion, h.planVersion),
        reviewFingerprint: derived(
          "reviewFingerprint",
          a.reviewFingerprint,
          h.reviewFingerprint,
        ),
        dispositions: a.dispositions,
      };
    }
    case "decide_review": {
      const a = DecisionInputSchemas.decide_review.parse(raw);
      if (a.handoffId && a.id && a.handoffId !== a.id) {
        throw new Error(
          `Review decision id ${a.id} differs from handoffId ${a.handoffId}; the decision id is the handoff id`,
        );
      }
      const handoffId = a.handoffId ?? a.id;
      if (!handoffId) {
        throw new Error("decide-review requires handoffId (or the legacy id)");
      }
      const h = assertCurrentHandoff(readHandoff(), state, handoffId, [
        "address_review_findings",
      ]);
      if (h.codeReviewFingerprint !== codeReviewFingerprint(state)) {
        throw new Error("Review findings changed");
      }
      const fingerprint = derived(
        "reviewFingerprint",
        a.reviewFingerprint,
        h.codeReviewFingerprint,
      );
      const ignore = [...a.ignore];
      if (a.ignoreRemaining) {
        const chosen = [...a.repair, ...a.ignore];
        // Follow-ups stay deferred; only findings that block need a choice.
        for (const { role, findingId } of blockingReviewFindings(state)) {
          if (
            !chosen.some((ref) =>
              ref.role === role && ref.findingId === findingId
            )
          ) ignore.push({ role, findingId });
        }
      }
      return {
        id: handoffId,
        reviewFingerprint: fingerprint,
        request: a.request,
        repair: a.repair,
        ignore,
      };
    }
    case "approve_review_fixes": {
      const a = DecisionInputSchemas.approve_review_fixes.parse(raw);
      const h = assertCurrentHandoff(readHandoff(), state, a.handoffId, [
        "approve_review_fixes",
      ]);
      if (h.codeReviewFingerprint !== codeReviewFingerprint(state)) {
        throw new Error("Review findings changed");
      }
      const fix = activeReviewFix(state);
      if (!fix) {
        throw new Error("Approval must match the current review repair plan");
      }
      return {
        id: derived("id", a.id, fix.id),
        handoffId: a.handoffId,
        request: a.request,
      };
    }
    case "ready": {
      const a = DecisionInputSchemas.ready.parse(raw);
      if (!a.handoffId) {
        if (a.commit === undefined) {
          throw new Error("ready requires handoffId (or the legacy commit)");
        }
        return { commit: a.commit, mergeRequest: a.mergeRequest };
      }
      const h = assertCurrentHandoff(readHandoff(), state, a.handoffId, [
        "authorize_merge",
      ]);
      return {
        commit: derived("commit", a.commit, h.commit),
        mergeRequest: a.mergeRequest,
      };
    }
  }
}
