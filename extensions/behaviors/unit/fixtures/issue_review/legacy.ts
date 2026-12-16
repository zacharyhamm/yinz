import {
  type LifecycleState,
  planningGeneration,
} from "../../../_lib/lifecycle.ts";

// Older drivers recorded decisions before the first UX review.
export function codeOnlyDecision(
  state: LifecycleState,
  decision: Pick<
    NonNullable<LifecycleState["reviewDecisions"]>[number],
    "id" | "reviewFingerprint" | "request" | "repair" | "ignore"
  >,
): LifecycleState {
  return {
    ...state,
    reviewDecisions: [...(state.reviewDecisions ?? []), {
      ...decision,
      planVersion: state.planVersion,
      commit: state.codeReview!.commit,
      codeReview: state.codeReview!,
      generation: planningGeneration(state),
    }],
  };
}
