/** Completion after a confirmed local merge. The caller holds the issue lock. */
import { z } from "npm:zod@4.6.7";
import {
  ActionSchemas,
  activeFollowUps,
  adoptedPlan,
  type AgendaCommand,
  checkCompletionIssue,
  completeAgenda,
  fileFollowUpItem,
  followUpMarker,
  type LifecycleState,
  linkFollowUpItem,
  missingFollowUp,
  readAgenda,
  transition,
} from "./lifecycle.ts";
import {
  bootstrapStateDigest,
  confirmBootstrapState,
  type Context,
  gitOperation,
  type Handle,
  normalizeReceipt,
  requireBootstrap,
  saveState,
} from "./runtime.ts";

export type Outcome = z.infer<typeof ActionSchemas.done>;

export interface CompletionDependencies {
  gitOperation: typeof gitOperation;
  readAgenda: typeof readAgenda;
  completeAgenda: typeof completeAgenda;
  fileFollowUpItem: typeof fileFollowUpItem;
  linkFollowUpItem: typeof linkFollowUpItem;
  missingFollowUp: typeof missingFollowUp;
}
export const completionDependencies: CompletionDependencies = {
  gitOperation,
  readAgenda,
  completeAgenda,
  fileFollowUpItem,
  linkFollowUpItem,
  missingFollowUp,
};

/**
 * Record the outcome, file each follow-up as its own Agenda item exactly once
 * (retrying by marker), and complete the Agenda issue. Idempotent once done.
 */
export async function completeIssue(
  context: Context,
  state: LifecycleState,
  outcome: Outcome,
  deps: CompletionDependencies = completionDependencies,
): Promise<{ state: LifecycleState; dataHandles: Handle[] }> {
  if (!state.receipt) {
    throw new Error("Completion requires a local merge receipt");
  }
  requireBootstrap(context, state.receipt.bootstrapPin);
  await deps.gitOperation(context, {
    action: "receipt",
    attemptId: state.receipt.attemptId,
  }).then((raw) => normalizeReceipt(raw, state));
  if (state.phase === "done") return { state, dataHandles: [] };
  // Validate the outcome before any Agenda write.
  transition(state, "done", outcome);
  const filed: Handle[] = [];
  const followUps = activeFollowUps(state);
  if (followUps.length) {
    await checkCompletionIssue(state.issue, deps.readAgenda);
  }
  const agenda: AgendaCommand | undefined = state.receipt.bootstrapPin
    ? (args) =>
      deps.gitOperation(context, {
        action: "bootstrap-follow-up",
        attemptId: state.receipt!.attemptId,
        argv: args,
      })
    : undefined;
  const validateFollowUp = () =>
    confirmBootstrapState(context, "file_follow_up", state);
  for (const followUp of followUps) {
    const marker = followUp.agendaItem?.marker ?? followUpMarker(followUp);
    if (followUp.agendaItem?.itemId) {
      const id = followUp.agendaItem.itemId;
      try {
        await validateFollowUp();
        await deps.linkFollowUpItem(state.issue, id, agenda);
        continue;
      } catch (error) {
        if (!await deps.missingFollowUp(state.issue.workspace, id)) throw error;
      }
    }
    if (followUp.agendaItem?.status !== "creating") {
      // Record intent first: a retry searches for the marker before adding.
      followUp.agendaItem = { marker, status: "creating" };
      filed.push(
        ...(await saveState(context, "file_follow_up", state)).dataHandles,
      );
    }
    await validateFollowUp();
    const itemId = await deps.fileFollowUpItem(
      state.issue,
      followUp,
      marker,
      agenda,
    );
    followUp.agendaItem = { marker, status: "created", itemId };
    filed.push(
      ...(await saveState(context, "file_follow_up", state)).dataHandles,
    );
    await validateFollowUp();
    await deps.linkFollowUpItem(state.issue, itemId, agenda);
  }
  let next = transition(state, "done", outcome);
  if (state.receipt.bootstrapPin) {
    const replay = z.object({
      outcome: ActionSchemas.done,
      stateDigest: z.string(),
    }).parse(
      await deps.gitOperation(context, {
        action: "bootstrap-complete",
        attemptId: state.receipt.attemptId,
        outcome,
        stateDigest: await bootstrapStateDigest(next),
      }),
    );
    next = transition(state, "done", replay.outcome);
    if (replay.stateDigest !== await bootstrapStateDigest(next)) {
      throw new Error(
        "Saved bootstrap completion differs from the current state",
      );
    }
  } else await deps.completeAgenda(state.issue);
  const saved = await saveState(context, "done", next);
  return { state: next, dataHandles: [...filed, ...saved.dataHandles] };
}

/**
 * The outcome drive records once a merge lands. By then the approved plan was
 * reviewed against these requirements, or its review was skipped by an adoption
 * the summary names (drive refuses to dispatch when Agenda changed), code and UX reviews were settled, verification passed and the
 * merge gate ran. The summary cites that evidence.
 */
export function automaticOutcome(state: LifecycleState): Outcome {
  const receipt = state.receipt;
  if (!receipt) throw new Error("Completion requires a local merge receipt");
  const parts = [
    `Merged ${receipt.mergedCommit} into local main at ${receipt.mergedAt}` +
    (receipt.focusedGate
      ? " after the approved focused checks passed."
      : receipt.ciStatus === "passed"
      ? " after the full CI gate passed."
      : ` with the CI gate waived: ${receipt.skipCiRequest ?? "waived"}.`),
  ];
  const adopted = adoptedPlan(state);
  if (adopted) {
    parts.push(
      `Adopted existing work at ${adopted.commit}; skipped stages: ${
        adopted.skipped.join(", ")
      }.`,
    );
  }
  if (state.plan) {
    const summary = state.plan.summary.trim();
    parts.push(
      `Plan version ${state.plan.version}: ${summary}${
        /[.!?]$/.test(summary) ? "" : "."
      }`,
    );
  }
  const deviated =
    state.codeReview?.steps.filter((step) => step.status === "deviated") ?? [];
  if (state.codeReview) {
    parts.push(
      deviated.length
        ? `Code review accepted deviations: ${
          deviated.map((step) =>
            `${step.id}${step.justification ? ` (${step.justification})` : ""}`
          ).join("; ")
        }.`
        : `Code review found every plan step implemented.`,
    );
  }
  const followUps = activeFollowUps(state).length;
  if (followUps) {
    parts.push(`${followUps} follow-up finding(s) filed as Agenda items.`);
  }
  parts.push("Recorded automatically after the merge landed.");
  return { outcomeMet: true, summary: parts.join(" ") };
}
