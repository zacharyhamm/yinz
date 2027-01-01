import { automaticOutcome, completeIssue } from "./issue_completion.ts";
import { closeoutPresentation } from "./issue_closeout.ts";
import {
  handoffMatchesState,
  handoffStateFields,
  nextStep,
} from "./handoff_next.ts";
/** Foreground orchestration up to a human decision, with durable pane recovery. */
import { z } from "npm:zod@4.6.7";
import {
  abortableSleep,
  acceptedEvidence,
  advanceParallelReview,
  AgentInputSchema,
  AgentTaskSchema,
  childState,
  defaultDependencies,
  finishRecovery,
  implementationEvidence,
  type IssueAgentContext,
  type IssueAgentDependencies,
  observeParallelReview,
  parallelReview,
  persistedTask,
  prepareTask,
  RecoverySchema,
  requireReviewCheckout,
  reserveParallelReview,
  resumeTask,
  retireParallelReview,
  reviewsTogether,
  runTask,
  taskBeforeDigest,
  taskNextDigest,
  withBefore,
} from "./issue_agents.ts";
import {
  ActionSchemas,
  activeFollowUps,
  activeMergeFailure,
  activeReviewFix,
  adoptedPlan,
  AUTO_REPAIR_ROUNDS,
  automaticRepairCount,
  blockingPlanFindings,
  canReplayReviews,
  codeReviewFingerprint,
  contestedRepairs,
  deferredPlanFindings,
  describeMergeFailure,
  effectivePlanFindings,
  hasCurrentCodeReview,
  implementationMergeGate,
  implementationReviewFingerprint,
  legacyRevision,
  type LifecycleState,
  LifecycleSummarySchema,
  pendingReviewFindings,
  planningGeneration,
  refreshImpact,
  refreshIssue,
  requireCurrentCodeReview,
  requireCurrentReviews,
  requireReviewAcceptance,
  reviewedHead,
  reviewFingerprint,
  selectableFollowUp,
  stateDigest,
  StateSchema,
  transition,
  UserRequestSchema,
  verificationFailureItems,
} from "./lifecycle.ts";
import {
  bootstrapSession,
  type Context,
  type Handle,
  InspectionSchema,
  loadState,
  needsCorrectedOutcome,
  normalizeReceipt,
  requireBootstrap,
  requireUnfenced,
  saveState,
  uniqueHandles,
} from "./runtime.ts";
import {
  checkLogQuery,
  displayCommand,
  preReviewConflict,
  runVerification,
  verificationChecklist,
} from "./verification.ts";
import {
  type Grant,
  inspectWorkerFailure,
  RecoveryBudget,
  type WorkerVerdict,
} from "./worker_recovery.ts";
import {
  AgentResponseSchema,
  ControlIdentitySchema,
  reportedBackground,
  unidentifiedBackground,
} from "./yinz_agent.ts";

import {
  baselineIdentity,
  type GitBaseline,
  ReviewReplay,
} from "./review_continuity.ts";

const Settings = AgentInputSchema.omit({ role: true, request: true });
const SettingsOverride = Settings.omit({
  startupTimeoutSeconds: true,
  timeoutSeconds: true,
}).partial().extend({
  startupTimeoutSeconds: Settings.shape.startupTimeoutSeconds.removeDefault()
    .optional(),
  timeoutSeconds: Settings.shape.timeoutSeconds.removeDefault().optional(),
});
export const DriveInputSchema = z.object({
  agent: SettingsOverride.optional(),
  control: ControlIdentitySchema.optional(),
  revisionApproval: z.object({
    handoffId: z.uuid(),
    request: UserRequestSchema,
  }).strict().optional(),
  // The user's standing request to repair every blocking review finding of
  // the current or next approved plan without asking, or its withdrawal.
  autoRepair: z.union([
    z.object({ request: UserRequestSchema }).strict(),
    z.object({ withdraw: z.literal(true) }).strict(),
  ]).optional(),
})
  .strip();
const LEGACY_AUTO_REPAIR_ROUNDS = 2;
const AutoRepairSchema = z.object({
  request: UserRequestSchema,
  createdAt: z.iso.datetime(),
  issueDigest: z.string(),
  generation: z.string().optional(),
  // Zero is pending until plan approval.
  planVersion: z.number().int().nonnegative(),
  rollbackId: z.uuid().optional(),
  rounds: z.number().int().nonnegative(),
  // Binding a pending request must preserve the limit the user authorized.
  maxRounds: z.literal([LEGACY_AUTO_REPAIR_ROUNDS, AUTO_REPAIR_ROUNDS])
    .optional(),
}).strict();

function autoRepairScopeMatches(
  auto: z.infer<typeof AutoRepairSchema>,
  state: LifecycleState,
) {
  if (
    auto.issueDigest !== state.issue.digest ||
    auto.rollbackId !== state.rollbackId
  ) return false;
  if (auto.generation === undefined) {
    // Legacy plan history cannot distinguish draft revisions from replaced approvals.
    return auto.planVersion > 0 ||
      (state.planVersion === 1 && !state.planningContext?.generation);
  }
  return auto.generation === planningGeneration(state);
}

/** Persisted decisions and the matching driver request both count on renewal. */
function autoRepairUsage(
  auto: z.infer<typeof AutoRepairSchema> | undefined,
  state: LifecycleState,
) {
  const bound = auto && auto.planVersion === state.planVersion &&
      autoRepairScopeMatches(auto, state)
    ? auto
    : undefined;
  return {
    bound,
    rounds: Math.max(automaticRepairCount(state), bound?.rounds ?? 0),
  };
}

function bindAutoRepair(
  auto: z.infer<typeof AutoRepairSchema> | undefined,
  state: LifecycleState,
) {
  if (
    auto?.planVersion !== 0 ||
    state.approval?.planVersion !== state.planVersion ||
    state.plan?.version !== state.planVersion ||
    !autoRepairScopeMatches(auto, state)
  ) return false;
  auto.planVersion = state.planVersion;
  return true;
}

/**
 * Consecutive ordinary wait timeouts, with accepted evidence and only pane
 * background work outstanding, before drive stops observing and hands off.
 */
export const BACKGROUND_STALL_TIMEOUTS = 2;
const BackgroundStallSchema = z.object({
  taskId: z.uuid(),
  role: AgentTaskSchema.shape.role,
  paneId: z.string().optional(),
  backgroundTasks: z.array(z.string()),
  commit: z.string().optional(),
  rounds: z.number().int().positive(),
  observedAt: z.iso.datetime(),
  // The child observation the stall rests on; any later observation supersedes it.
  child: z.object({
    phase: z.enum(["waiting", "background"]),
    outcome: z.string().optional(),
    updatedAt: z.iso.datetime(),
  }).strict(),
}).strict();
const AutomaticRevisionSchema = z.object({
  generation: z.string(),
  assignment: AgentTaskSchema,
  previousAssignmentId: z.uuid().optional(),
  recoveryId: z.uuid().optional(),
}).strict();
export const DriverSchema = z.object({
  control: ControlIdentitySchema.optional(),
  controlRecoveryId: z.uuid().optional(),
  agent: Settings.optional(),
  assignmentId: z.uuid().optional(),
  implementation: AgentTaskSchema.optional(),
  automaticRevision: AutomaticRevisionSchema.optional(),
  revisionAuthorization: z.object({
    handoffId: z.uuid(),
    request: UserRequestSchema,
    createdAt: z.iso.datetime(),
    assignment: AgentTaskSchema,
    previousAssignmentId: z.uuid().optional(),
    recoveryId: z.uuid().optional(),
  }).strict().optional(),
  // Accepted evidence whose pane kept reporting background work; repeated drive
  // calls re-present this blocker instead of observing the same task again.
  backgroundStall: BackgroundStallSchema.optional(),
  autoRepair: AutoRepairSchema.optional(),
}).strict();

/** Saves a state that approves its plan: `approve`, or an adoption's request. */
export async function saveApproval(
  context: Context,
  approved: LifecycleState,
  action: "approve" | "adopt" = "approve",
) {
  const driver = DriverSchema.parse(await context.readResource("driver") ?? {});
  // Bind first so even an interrupted approve --no-drive cannot transfer the request.
  const binding = bindAutoRepair(driver.autoRepair, approved)
    ? await context.writeResource("driver", "driver", driver)
    : undefined;
  const saved = await saveState(context, action, approved);
  if (binding) saved.dataHandles.unshift(binding);
  return saved;
}

/** The worker a handoff reports, without the task's prompt or evidence. */
const AssignmentRefSchema = z.object({
  id: z.uuid(),
  role: AgentTaskSchema.shape.role,
  behaviorName: z.string(),
}).strict();
/** The UX review beside the technical review, as last observed. */
const ParallelRefSchema = AssignmentRefSchema.extend({
  // Absent from handoffs saved before drive recorded it.
  status: z.enum(["working", "accepted", "stopped"]).optional(),
  reason: z.string().optional(),
  paneId: z.string().optional(),
});
/** The completed implementation a handoff reports. */
const ImplementationRefSchema = z.object({
  id: z.uuid(),
  commit: z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/),
  summary: z.string().min(1),
}).strict();
/**
 * A human decision or blocker. It names the exact lifecycle state by canonical
 * digest and carries only what its readers use; the presentation holds the
 * rendered evidence. Handoffs saved before compaction embed `state`,
 * `assignment` and `implementation` instead and still parse.
 */
export const HandoffSchema = z.object({
  id: z.uuid(),
  status: z.enum(["current", "invalidated"]),
  decision: z.enum([
    "authorize_plan_revision",
    "approve_plan",
    "prepare_worktree",
    "authorize_merge",
    "address_review_findings",
    // Legacy: saved before repair planning was retired; drive no longer issues it.
    "approve_review_fixes",
    "integrate",
    "summarize",
    "authorize_closeout",
    "resume_closeout",
    "complete",
    "blocked",
  ]),
  reason: z.string().min(1),
  createdAt: z.iso.datetime(),
  stateDigest: z.string().regex(/^[0-9a-f]{64}$/).optional(),
  lifecycle: LifecycleSummarySchema.optional(),
  assignmentRef: AssignmentRefSchema.optional(),
  // The UX review still running beside the technical review in assignmentRef.
  parallelRef: ParallelRefSchema.optional(),
  implementationRef: ImplementationRefSchema.optional(),
  // Legacy embedded records.
  state: StateSchema.optional(),
  assignment: AgentTaskSchema.optional(),
  implementation: AgentTaskSchema.optional(),
  recoveryId: z.uuid().optional(),
  proposedPlanVersion: z.number().int().positive().optional(),
  planVersion: z.number().int().positive().optional(),
  commit: z.string().optional(),
  reviewFingerprint: z.string().optional(),
  codeReviewFingerprint: z.string().optional(),
  // Set when drive stopped because the Agenda item no longer matches the state.
  requirementsChange: z.object({
    previousDigest: z.string(),
    digest: z.string(),
    changes: z.array(z.string()),
    invalidates: z.array(z.string()),
  }).strict().optional(),
  presentation: z.string().min(1),
}).strict();
export type Handoff = z.infer<typeof HandoffSchema>;
type Task = z.infer<typeof AgentTaskSchema>;

/** The worker task a handoff names, in either record shape. */
export function handoffAssignmentId(handoff: Handoff): string | undefined {
  return handoff.assignmentRef?.id ?? handoff.assignment?.id;
}

/** Every failed merge attempt, so a later pass cannot hide a flake. */
function mergeAttemptLines(state: LifecycleState, issueName: string) {
  const failures = state.mergeFailures ?? [];
  const recorded = new Set(failures.map((failure) => failure.attemptId));
  // A receipt can name failures from before this state recorded them.
  const earlier = (state.receipt?.previousAttempts ?? []).filter((attempt) =>
    !recorded.has(attempt.attemptId)
  );
  if (!failures.length && !earlier.length) return [];
  const lines = ["Merge attempts:"];
  for (const attempt of earlier) {
    lines.push(
      `- ${attempt.attemptId}: failed; ${attempt.summary}` +
        (attempt.log ? `; log: ${attempt.log}` : ""),
    );
  }
  for (const failure of failures) {
    lines.push(`- ${failure.attemptId} at ${failure.at}: ${failure.summary}`);
    if (failure.phases.length) {
      lines.push(
        `  phases: ${
          failure.phases.map((phase) => `${phase.name} ${phase.status}`).join(
            ", ",
          )
        }`,
      );
    }
    if (failure.failedTests.length) {
      lines.push(
        `  failed tests: ${failure.failedTests.join(", ")}` +
          (failure.failedTestsTruncated
            ? ` (+${failure.failedTestsTruncated} more in the log)`
            : ""),
      );
    }
    if (failure.log) lines.push(`  log: ${failure.log}`);
    lines.push(`  output: ${checkLogQuery(issueName, failure.logResource)}`);
  }
  if (state.receipt) {
    lines.push(
      `- ${state.receipt.attemptId}: merged ${state.receipt.mergedCommit}`,
    );
  }
  return lines;
}

/** The controller settles findings without the user, so approval must name them. */
function controllerDispositions(state: LifecycleState): string[] {
  const fingerprint = reviewFingerprint(state);
  const dispositions = (state.planningContext?.adjudications ?? [])
    .filter((a) => a.reviewFingerprint === fingerprint)
    .flatMap((a) => a.dispositions);
  if (!dispositions.length) return [];
  return [
    "Plan findings settled by the controlling agent, not by you",
    ...dispositions.map((d) => {
      const reported = state.planReview?.findings.find((f) =>
        f.id === d.findingId
      );
      return `- review_plan/${d.findingId} (reported as ${
        reported?.severity ?? "unknown"
      }): ${d.disposition}${
        d.severity ? ` to ${d.severity}` : ""
      }. ${d.rationale}`;
    }),
  ];
}

function present(
  handoff: Omit<Handoff, "presentation">,
  state: LifecycleState,
  issueName: string,
  bootstrap: ReturnType<typeof bootstrapSession>,
  automaticRounds: number,
) {
  const brief = state.plan?.constraints !== undefined;
  const approving = brief && handoff.decision === "approve_plan";
  const lines = [
    `Issue ${state.issue.workspace}/${state.issue.itemId}: ${state.issue.text}`,
    `Handoff ${handoff.id}: ${handoff.decision}`,
    handoff.reason,
    ...(handoff.planVersion ? [`Plan version: ${handoff.planVersion}`] : []),
    ...(handoff.commit ? [`Commit: ${handoff.commit}`] : []),
    ...(approving ? [] : [`Requirements: ${state.issue.note}`]),
    ...(handoff.requirementsChange
      ? [
        "Requirements changes:",
        ...handoff.requirementsChange.changes.map((change) => `  ${change}`),
        ...(handoff.requirementsChange.invalidates.length
          ? [
            "Refresh would invalidate:",
            ...handoff.requirementsChange.invalidates.map((item) =>
              `- ${item}`
            ),
          ]
          : []),
      ]
      : []),
    ...(approving ? [] : state.workerAgent
      ? [
        `Saved worker choice: ${state.workerAgent.kind}; model: ${
          state.workerAgent.model ?? "provider default"
        }; effort: ${state.workerAgent.effort ?? "provider default"}`,
      ]
      : ["Saved worker choice: none; explicit agent settings required."]),
  ];
  if (handoff.decision === "authorize_plan_revision") {
    lines.push(
      `Proposed next plan version: ${handoff.proposedPlanVersion}`,
      "Revision authorization does not approve implementation or merge.",
      ...(state.planReview && state.plan
        ? [
          "Alternatively, inspect cited code and adjudicate supported findings. Accepted unresolved blocking risks still require user direction.",
          "The user may instead decide this plan is sufficient: approving with --ignore defers the named findings, unresolved, to implementation review. Only the user's explicit direction can do this; pending workers, stale handoffs and invalid evidence still block.",
        ]
        : []),
    );
  }
  const deferred = deferredPlanFindings(state);
  if (deferred) {
    lines.push(
      `Plan findings the user deferred at approval of plan ${
        state.approval!.planVersion
      } (unresolved; implementation reviews revisit them):`,
      ...deferred.findings.map((f) =>
        `- review_plan/${f.id} (${f.severity}): ${f.description}`
      ),
      `Deferral request: ${state.approval!.request}`,
    );
  }
  const adopted = adoptedPlan(state);
  if (adopted) {
    lines.push(
      `Adopted existing work: commit ${adopted.commit} on ${adopted.branch} in ${adopted.worktree}`,
      `Skipped at adoption: ${
        adopted.skipped.join(", ")
      }. The plan below describes the delivered change and was never reviewed.`,
      `Adoption request: ${adopted.request}`,
    );
  }
  if (state.reviewReplay) {
    const { from, ux, onto, rebased } = state.reviewReplay;
    const sources = ux ? `${from} (technical) and ${ux.from} (UX)` : from;
    lines.push(
      `Git replayed the reviewed changes from ${sources} cleanly onto ${onto}. Checks and authorization apply to ${rebased}.`,
    );
  }
  if (handoff.decision === "address_review_findings") {
    lines.push(
      "Which findings would you like addressed? You may ignore any findings or sign off on merge with findings outstanding.",
      "Selected findings go straight to a repair worker. Review the original issue and the evidence below before extending repair scope.",
      ...contestedRepairs(state).map((r) =>
        `Repair worker reported ${r.finding.role}/${r.finding.findingId} as ${r.status}: ${r.rationale}`
      ),
      ...pendingReviewFindings(state).map(({ role, findingId, finding }) => {
        const review = role === "review_code"
          ? state.codeReview
          : state.uxReview;
        const kind = finding.reopening
          ? "Reopened"
          : finding.origin
          ? "Persistent"
          : review?.scope?.kind === "delta"
          ? "Repair regression"
          : "Pending";
        const attempts = (state.reviewDecisions ?? []).flatMap((d) =>
          d.planVersion === state.planVersion &&
            d.rollbackId === state.rollbackId &&
            d.result && d.repair.some((r) =>
              r.role === role && r.findingId === findingId
            )
            ? [d.result.commit]
            : []
        );
        return `${kind} ${role}/${findingId} (${finding.severity}): ${finding.description}${
          attempts.length
            ? ` Previous repair attempts: ${attempts.join(", ")}`
            : ""
        }`;
      }),
    );
  }
  if (handoff.decision === "approve_review_fixes") {
    lines.push(
      "Legacy repair-plan approval: approving lets the saved plan guide the repair worker. Running drive instead dispatches the repair worker without it.",
    );
  }
  const followUps = activeFollowUps(state);
  // After completion (automatic in drive), report what was filed.
  const completed = state.phase === "done";
  if (
    followUps.length &&
    (completed ||
      ["address_review_findings", "authorize_merge", "summarize"].includes(
        handoff.decision,
      ))
  ) {
    lines.push(
      `Follow-ups (${
        followUps.map((f) => f.detail.severity).filter((v, i, a) =>
          a.indexOf(v) === i
        ).join("/")
      } severity, not repaired${
        completed
          ? "; filed as separate Agenda items"
          : handoff.decision === "summarize"
          ? "; summarize files each as a separate Agenda item"
          : "; select one of the current reviews with --repair to fix it now"
      }):`,
      ...followUps.map((f) =>
        `- ${f.finding.role}/${f.finding.findingId}: ${f.detail.description}${
          f.agendaItem?.itemId ? ` (Agenda item ${f.agendaItem.itemId})` : ""
        }${
          completed || handoff.decision === "summarize" ||
            selectableFollowUp(state, f)
            ? ""
            : ` (from an earlier review at ${f.commit}; not selectable)`
        }`
      ),
    );
  }
  if (state.outcome) lines.push(`Recorded outcome: ${state.outcome.summary}`);
  for (const decision of approving ? [] : state.reviewDecisions ?? []) {
    const commits = decision.uxReview &&
        decision.uxReview.commit !== decision.codeReview.commit
      ? `${decision.codeReview.commit} (technical) and ${decision.uxReview.commit} (UX)`
      : decision.codeReview.commit;
    lines.push(
      `Review decision ${decision.id}: ${decision.request}`,
      `Decision scope: ${decision.reviewFingerprint} at ${commits}. Historical decisions do not authorize current review evidence.`,
      `Selected repairs: ${
        decision.repair.map((f) => `${f.role}/${f.findingId}`).join(", ") ||
        "None"
      }`,
      `Ignored (remain unresolved): ${
        decision.ignore.map((f) => `${f.role}/${f.findingId}`).join(", ") ||
        "None"
      }`,
    );
    if (decision.plan) {
      lines.push(
        `Repair plan: ${decision.plan.summary}`,
        ...decision.plan.steps.map((step) =>
          `- ${step.id}: ${step.description} (${step.files.join(", ")})`
        ),
        ...(decision.plan.findingMappings ?? []).map((m) =>
          `- Repair mapping ${m.finding.role}/${m.finding.findingId} (${m.finding.reviewFingerprint}): steps ${
            m.steps.join(", ")
          }; checks ${m.checks.join(", ")}`
        ),
        ...(decision.plan.scopeChanges ?? []).map((change) =>
          `Proposed scope change: ${change}`
        ),
        ...(decision.plan.proposedTradeoffs ?? []).map((tradeoff) =>
          `Worker-proposed tradeoff: ${tradeoff}`
        ),
        `Repair tests: ${decision.plan.testingStrategy}`,
        ...decision.plan.checks.map((check) =>
          `- ${check.id}: ${displayCommand(check.command)}`
        ),
        ...(decision.plan.assumptions ?? []).map((a) => `Assumption: ${a}`),
      );
    }
    if (decision.result) {
      lines.push(
        `Repairs committed at ${decision.result.commit}: ${decision.result.summary}`,
        ...(decision.result.responses ?? []).map((r) =>
          `- Repair response ${r.finding.role}/${r.finding.findingId}: ${r.status}. ${r.rationale} Evidence: ${
            r.evidence.join("; ")
          }. Implementation claims require reviewer verification.`
        ),
      );
    }
  }
  if (!brief && state.planningContext) {
    const context = state.planningContext;
    if (context.userFeedback.length) {
      lines.push(
        "Recorded user feedback:",
        ...context.userFeedback.map((f) =>
          `- At plan ${f.planVersion}: ${f.request}`
        ),
      );
    }
    if (context.acceptedDecisions.length) {
      lines.push(
        "Worker-proposed accepted planning decisions (retain their recorded approval scope):",
        ...context.acceptedDecisions.map((decision) => `- ${decision}`),
      );
    }
    if (context.history.length) {
      lines.push("Planning history (not current approval evidence):");
    }
    for (const entry of context.history) {
      lines.push(
        `- Generation ${entry.generation}, plan ${entry.plan.version}: ${entry.plan.summary}`,
      );
      for (const finding of entry.review?.findings ?? []) {
        lines.push(
          `  ${finding.id} (${finding.severity}): ${finding.description}${
            finding.resolution ? ` Resolved: ${finding.resolution}` : ""
          }`,
        );
      }
      if (entry.plan.revision) {
        lines.push(`  Revision: ${entry.plan.revision.summary}`);
      }
    }
    for (const adjudication of context.adjudications) {
      for (const disposition of adjudication.dispositions) {
        lines.push(
          `Plan ${adjudication.planVersion} disposition, ${disposition.findingId}: ${disposition.disposition}${
            disposition.severity ? ` to ${disposition.severity}` : ""
          }. ${disposition.rationale} Evidence: ${
            disposition.evidence.join("; ")
          }`,
        );
      }
    }
  }
  if (state.plan?.revision) {
    lines.push(
      `Revision changes: ${state.plan.revision.summary}`,
      "Finding responses and disagreements:",
    );
    for (const response of state.plan.revision.responses) {
      lines.push(
        `- ${response.findingId}: ${response.status}. ${response.rationale} Evidence: ${
          response.evidence.join("; ")
        }`,
      );
    }
  }
  if (!brief && state.planReview) {
    lines.push(
      "Effective current plan findings:",
      ...effectivePlanFindings(state).map((f) =>
        `- ${f.id}: ${f.severity}${
          f.resolution
            ? `, resolved: ${f.resolution}`
            : deferred?.findings.some((d) => d.id === f.id)
            ? ", unresolved (deferred by the user to implementation review)"
            : ", unresolved"
        }`
      ),
    );
  }
  if (!brief && state.classification) {
    lines.push(`Investigation: ${state.classification.summary}`);
  }
  if (state.plan) {
    if (state.plan.constraints) {
      lines.push(
        "Desired outcome",
        state.plan.summary,
        "Required constraints",
        ...(state.plan.constraints.length
          ? state.plan.constraints.map((c) => `- ${c}`)
          : ["- None."]),
        "Implementation steps",
        ...state.plan.steps.map((step, index) =>
          approving
            ? `${index + 1}. ${step.description}`
            : `- ${step.id}: ${step.description}`
        ),
      );
    } else {
      lines.push(
        `Proposed behavior: ${state.plan.summary}`,
        "Implementation steps:",
        ...state.plan.steps.map((step) =>
          `- ${step.id}: ${step.description} (${step.files?.join(", ")})`
        ),
        `Tests: ${state.plan.testingStrategy}`,
      );
    }
    if (state.plan.checks) {
      lines.push(
        brief
          ? "Verification checks"
          : "Checks (run verbatim in the issue worktree before merge authorization):",
        ...state.plan.checks.map((check) =>
          brief
            ? `- ${displayCommand(check.command)}`
            : `- ${check.id}: ${displayCommand(check.command)} (covers ${
              check.covers.join(", ")
            })`
        ),
      );
    } else if (!brief) {
      lines.push("Checks: none; this legacy plan predates structured checks.");
    }
    if (!brief) {
      lines.push(
        "Assumptions:",
        ...(state.plan.assumptions?.length
          ? state.plan.assumptions.map((value) => `- ${value}`)
          : [
            "- No assumptions recorded; assess the investigation and plan risks.",
          ]),
      );
    }
  }
  for (
    const [label, review] of [
      ["Plan review", state.planReview],
      ["Code review", state.codeReview],
      ["UX review", state.uxReview],
    ] as const
  ) {
    if (!review) continue;
    if (brief && label === "Plan review") {
      if (deferred) continue;
      const pending = effectivePlanFindings(state).filter((f) => !f.resolution);
      if (pending.length) {
        lines.push(
          "Unresolved plan findings",
          ...pending.map((f) =>
            [
              `- review_plan/${f.id} (${f.severity})`,
              f.description,
              f.requirement,
              f.mechanism,
              f.evidence?.join(", "),
            ].filter(Boolean).join(" ")
          ),
        );
      }
      if (approving) lines.push(...controllerDispositions(state));
      continue;
    }
    lines.push(`${label} findings:`);
    lines.push(
      ...(review.findings.length
        ? review.findings.map((finding) =>
          `- ${finding.severity} ${finding.id}: ${finding.description}${
            finding.origin
              ? ` ${
                finding.reopening ? "Reopened concern" : "Historical continuity"
              }: ${finding.origin.role}/${finding.origin.findingId} from ${finding.origin.reviewFingerprint}.`
              : ""
          }${finding.resolution ? ` Resolution: ${finding.resolution}` : ""}${
            finding.requirement ? ` Requirement: ${finding.requirement}` : ""
          }${finding.mechanism ? ` Failure: ${finding.mechanism}` : ""}${
            "comparison" in finding && finding.comparison
              ? ` Comparison in ${finding.comparison.path}: ${finding.comparison.before} → ${finding.comparison.after}. ${
                finding.comparison.issueQuote
                  ? `Issue: ${finding.comparison.issueQuote}`
                  : `Original behavior: ${finding.comparison.original}`
              }`
              : ""
          }${
            finding.evidence?.length
              ? ` Evidence: ${finding.evidence.join("; ")}`
              : ""
          }`
        )
        : ["- No findings."]),
    );
  }
  if (handoff.implementationRef) {
    lines.push(`Delivered change: ${handoff.implementationRef.summary}`);
  }
  if (state.uxReview) {
    const assessment = state.uxReview.assessment;
    lines.push(
      `UX assessment: ${assessment.impact}. ${assessment.summary}`,
      "Assessed user tasks, workflows and paths:",
      ...assessment.assessedPaths.map((path) => `- ${path}`),
      `UX limitations: ${
        assessment.limitations.join("; ") || "None recorded."
      }`,
      "UX reviewer-reported checks (advisory):",
      ...(state.uxReview.preliminaryChecks?.length
        ? state.uxReview.preliminaryChecks.map((check) =>
          `- ${check.command}: ${check.result}. ${check.summary}`
        )
        : ["- No preliminary checks recorded."]),
    );
  }
  if (state.codeReview) {
    lines.push("Delivered change coverage:");
    for (const step of state.codeReview.steps) {
      lines.push(
        `- ${step.id}: ${step.status}${
          step.justification ? ` (${step.justification})` : ""
        }`,
      );
    }
    lines.push("Verification results:");
    const gate = state.plan &&
      implementationMergeGate(state, { pin: bootstrap?.pin });
    if (gate?.kind === "legacy") {
      lines.push(
        `- No deterministic verification: plan version ${
          state.plan!.version
        } predates structured checks.`,
      );
    } else if (gate?.kind === "passed" || gate?.kind === "failed") {
      lines.push(...verificationChecklist(issueName, gate.verification));
    } else {
      lines.push("- The plan's checks have not run for this commit.");
    }
    lines.push(
      gate?.kind === "legacy"
        ? "Reviewer-reported checks:"
        : "Reviewer-reported checks (advisory):",
    );
    lines.push(
      ...(state.codeReview.preliminaryChecks?.length
        ? state.codeReview.preliminaryChecks.map((check) =>
          `- ${check.command}: ${check.result}. ${check.summary}`
        )
        : ["- No preliminary checks recorded."]),
    );
    lines.push(
      bootstrap
        ? "The foreground guarded merge reruns the approved checks on the exact rebased candidate under the recorded CI waiver."
        : state.approval?.focusedChecks
        ? `The focused gate reruns the approved checks after rebase. Approval request: ${state.approval.request}`
        : "The full CI gate runs during authorized integration unless the user explicitly waives it.",
    );
  }
  lines.push(...mergeAttemptLines(state, issueName));
  if (state.mergeAuthorization) {
    const authorization = state.mergeAuthorization;
    lines.push(
      `Merge authorization for ${authorization.commit} (plan version ${authorization.planVersion}): ${authorization.request}`,
    );
  }
  if (handoff.assignmentRef && !approving) {
    lines.push(
      `Worker: ${handoff.assignmentRef.role}, task ${handoff.assignmentRef.id}, behavior ${handoff.assignmentRef.behaviorName}`,
    );
  }
  if (handoff.parallelRef) {
    lines.push(
      `Parallel worker: ${handoff.parallelRef.role}, task ${handoff.parallelRef.id}, behavior ${handoff.parallelRef.behaviorName}. ${
        parallelProgress(handoff)
      } Rollback, restart, repair or refresh discards it.`,
    );
  }
  lines.push(
    "The controlling agent must collect and present this result before ending its turn.",
    nextStep(handoff, state, bootstrap, automaticRounds),
  );
  return lines.join("\n");
}

function parallelProgress({ parallelRef, requirementsChange }: {
  parallelRef?: Handoff["parallelRef"];
  requirementsChange?: Handoff["requirementsChange"];
}) {
  if (requirementsChange) {
    return "It reviewed the previous requirements. Its evidence can't be submitted or imported unless the previous Agenda text is restored.";
  }
  if (parallelRef?.status === "accepted") {
    return "Its evidence is accepted. drive imports it after the technical review.";
  }
  if (parallelRef?.status === "stopped") {
    return `It stopped: ${parallelRef.reason}. Inspect pane ${
      parallelRef.paneId ?? "unknown"
    }. drive makes it the current task after the technical review; recovery commands apply to it from then on.`;
  }
  return "It keeps reviewing this commit and can still submit. drive imports its evidence after the technical review.";
}

/**
 * What the parallel UX review is doing. An observation still in progress is
 * newer than the worker's saved failure, so that failure counts only after it.
 */
async function parallelReference(
  context: IssueAgentContext,
  task: Task,
  observing: boolean,
  failure?: unknown,
): Promise<NonNullable<Handoff["parallelRef"]>> {
  const child = await childState(context, task).catch((error) => {
    failure ??= error;
    return undefined;
  });
  const accepted = await acceptedEvidence(context, task).then(
    () => true,
    () => false,
  );
  const error = child?.phase === "completed" &&
      !child.backgroundTasks.length && !accepted
    ? new Error("its turn ended without accepted evidence")
    : child?.lastError
    ? new Error(child.lastError)
    : failure;
  const verdict = observing || error === undefined
    ? undefined
    : await inspectWorkerFailure(context, task, error);
  // A busy worker, or one whose connection dropped once, may still finish.
  const stopped = verdict?.kind === "human" ||
    verdict?.class === "preflight" ||
    (verdict?.class === "reobserve" && failure !== undefined);
  const reason = (error instanceof Error ? error.message : String(error))
    .trim().split("\n")[0].replace(/\.$/, "");
  return {
    id: task.id,
    role: task.role,
    behaviorName: task.behaviorName,
    status: stopped ? "stopped" : accepted ? "accepted" : "working",
    ...(stopped
      ? {
        reason: child?.outcome && child.outcome !== "completed" &&
            !reason.includes(child.outcome)
          ? `${child.outcome}: ${reason}`
          : reason,
      }
      : {}),
    ...(child?.paneId ? { paneId: child.paneId } : {}),
  };
}

/** Facts about a correlated ordinary timeout, for logs and the background-stall bound. */
async function timeoutDiagnosis(context: IssueAgentContext, task: Task) {
  const child = await childState(context, task);
  const { backgroundTasks, agentState } = reportedBackground(child);
  // The same validation import applies: accepted, for this assignment and digest.
  const receipt = await acceptedEvidence(context, task).catch(() => undefined);
  return {
    child,
    phase: child.phase,
    paneId: child.paneId,
    agentState,
    backgroundTasks,
    receipt,
    // A submitted prompt is required; a spawned pane has no turn to finish.
    backgroundOnly: !!receipt &&
      (child.phase === "background" ||
        (child.phase === "waiting" && backgroundTasks.length > 0)),
  };
}

function backgroundStallReason(stall: z.infer<typeof BackgroundStallSchema>) {
  // A flag without IDs rests on Claude's session registry or an older Yinz build.
  const work = stall.backgroundTasks.length === 0
    ? "background work (no task IDs reported)"
    : unidentifiedBackground(stall.backgroundTasks)
    ? "background work without task IDs (Claude's session registry or an older Yinz build)"
    : `background work [${stall.backgroundTasks.join(", ")}]`;
  return [
    `Pane task ${stall.taskId} (${stall.role}) has an accepted Swamp evidence submission${
      stall.commit ? ` for commit ${stall.commit}` : ""
    }, but pane ${
      stall.paneId ?? "unknown"
    } still reports ${work} after ${stall.rounds} consecutive ordinary wait timeouts.`,
    // Yinz cannot tell a running foreground turn from a finished one that left
    // background work, so say so unless the child observed that turn's answer.
    ...(stall.child.phase === "background" ? [] : [
      "Yinz has not confirmed that the foreground turn ended; check that the pane is idle at its prompt before authorizing.",
    ]),
    "drive will not wait on this task again or launch another worker.",
    `With the user's explicit authorization, import the accepted evidence without waiting on, prompting or closing the pane: accept-submission {taskId: "${stall.taskId}", request: "<the user's actual authorization>"}.`,
    "To observe the pane again instead, run resume-agent.",
  ].join(" ");
}

async function workerBlocker(
  context: IssueAgentContext,
  task: Task,
  error: unknown,
  verdict?: WorkerVerdict,
  grant?: Grant,
) {
  const child = await childState(context, task).catch(() => undefined);
  let observed: string | undefined;
  if (child?.rawResponse) {
    try {
      const response = AgentResponseSchema.parse(
        JSON.parse(child.rawResponse),
      );
      observed = `Latest response: outcome ${response.outcome}, server ${
        response.server_instance ?? "unspecified"
      }, turn ${response.turn_id ?? "unspecified"}, submission ${
        response.submission_id ?? "unspecified"
      }; expected server ${child.launchServer ?? "unknown"}, turn ${
        child.turnId ?? "unknown"
      }.`;
    } catch { /* The original error retains malformed-response details. */ }
  }
  let recovery: string | undefined;
  if (verdict?.kind === "human") {
    recovery = `Automatic recovery not applicable: ${verdict.reason}.`;
  } else if (verdict?.kind === "retry" && grant && !grant.allowed) {
    recovery =
      `Automatic ${verdict.class} recovery exhausted after ${grant.attempt} attempt(s) over ${
        Math.round(grant.elapsedMs / 1000)
      }s (${
        grant.exhausted === "deadline"
          ? "8 h drive deadline"
          : `limit ${grant.limit}`
      }). Rerunning drive starts a new bounded budget.`;
  }
  return new Error([
    error instanceof Error ? error.message : String(error),
    ...(observed ? [observed] : []),
    `Original task ${task.id}, child ${task.behaviorName}, session ${task.config.session}, pane ${
      child?.paneId ?? "unknown"
    }, conversation ${child?.conversationId ?? "unknown"}, submission ${
      child?.submissionId ?? "unknown"
    }.`,
    ...(recovery ? [recovery] : []),
    task.status === "completed" && task.cleanup === "pending"
      ? "Evidence is already imported; only guarded pane cleanup remains. Resolve the named guard, then drive; do not discard or restart."
      : "Completion is not reconciled. Inspect the saved child state and original submission with resume-agent; do not resend the prompt or infer termination from a closed pane or elapsed time.",
  ].join("\n"));
}

/**
 * Runs `first`, then re-observes the original task through resumeTask while
 * a correlated failure is retryable within the invocation's budget. A retry
 * never resends a prompt or spawns after a launch intent; every other
 * outcome blocks immediately with the reason.
 */
async function settle(
  context: IssueAgentContext,
  dependencies: IssueAgentDependencies,
  budget: RecoveryBudget,
  handles: Handle[],
  expected: Task,
  first: () => Promise<{ dataHandles: Handle[] }>,
  onTimeout: (task: Task) => Promise<{ dataHandles: Handle[] } | undefined>,
  // The parallel review lives outside agent-task and is observed in its own way.
  observeAgain?: () => Promise<{ dataHandles: Handle[] }>,
) {
  let attempt = first;
  while (true) {
    try {
      handles.push(...(await attempt()).dataHandles);
      return;
    } catch (error) {
      context.signal.throwIfAborted();
      const raw = observeAgain
        ? expected
        : await context.readResource("agent-task").catch(() => null);
      const parsed = AgentTaskSchema.safeParse(raw);
      // runTask can fail before saving its task; never judge the previous one.
      const current = parsed.success && parsed.data.id === expected.id
        ? parsed.data
        : undefined;
      const task = current ?? expected;
      const verdict: WorkerVerdict = current
        ? await inspectWorkerFailure(context, current, error).catch((
          failure,
        ) => ({
          kind: "human" as const,
          reason: `recovery classification failed: ${
            failure instanceof Error ? failure.message : failure
          }`,
        }))
        : {
          kind: "human",
          reason:
            `the saved assignment is not the expected task ${expected.id}`,
        };
      const grant = verdict.kind === "retry"
        ? budget.take(task.id, verdict.class)
        : undefined;
      if (verdict.kind !== "retry" || !grant?.allowed) {
        throw await workerBlocker(context, task, error, verdict, grant);
      }
      // The parallel review also stops here on request, whatever the failure.
      if (verdict.class === "long_wait" || observeAgain) {
        const stalled = await onTimeout(task);
        if (stalled) return stalled;
      }
      context.logger.info(
        "Automatic recovery of original task {task} ({class} attempt {attempt}/{limit}, {elapsed}s elapsed): {reason}; waiting {delay} ms; no prompt is resent and no pane is spawned",
        {
          task: task.id,
          class: verdict.class,
          attempt: grant.attempt,
          limit: grant.limit,
          elapsed: Math.round(grant.elapsedMs / 1000),
          reason: verdict.reason,
          delay: grant.delayMs,
        },
      );
      if (grant.delayMs) {
        await (dependencies.sleep ?? abortableSleep)(
          grant.delayMs,
          context.signal,
        );
      }
      attempt = observeAgain ?? (() => resumeTask(context, dependencies));
    }
  }
}

export const ImplementArgsSchema = z.object({
  worktree: z.string().trim().min(1).optional(),
  branch: z.string().trim().min(1).optional(),
});

/**
 * Binds implementation to the recorded worker worktree, defaulting its branch
 * to the recorded implementation branch or the branch checked out there.
 * Legacy creation, and a worktree that closeout may have removed, require an
 * explicit worktree and branch. The caller owns the issue lock.
 */
export async function adoptWorkerWorktree(
  context: Context,
  state: LifecycleState,
  args: z.infer<typeof ImplementArgsSchema>,
  deps: Pick<IssueAgentDependencies, "realPath" | "inspect" | "gitOperation">,
) {
  const recorded = Boolean(state.workerWorktree || state.implementation);
  if (state.closeout?.authorizedRequest && (!args.worktree || !args.branch)) {
    throw new Error(
      "Closeout may have removed the recorded worktree; deliberately select a new worktree and supply both worktree and branch to implement",
    );
  }
  let worktree = args.worktree ?? state.workerWorktree ??
    state.implementation?.worktree;
  if (!recorded && (!worktree || !args.branch)) {
    throw new Error(
      "Legacy issue without a recorded worker worktree: supply both worktree and branch to implement",
    );
  }
  if (!worktree) throw new Error("Implementation requires a worktree");
  // Only adoptions canonicalize; legacy creation passes the path through.
  if (recorded) worktree = await deps.realPath(worktree);
  let branch = args.branch ?? state.implementation?.branch;
  if (!branch) {
    const repo = await deps.inspect(context, worktree);
    if (!repo.branch || repo.branch === "main") {
      throw new Error(
        `Recorded worker worktree ${worktree} is ${
          repo.branch ? "on main" : "at a detached HEAD"
        }; check out the issue's feature branch there, or run implement with an explicit worktree and branch, then drive`,
      );
    }
    branch = repo.branch;
  }
  const implementation = { worktree, branch };
  // Validate the phase, approval and closeout before creating or claiming Git state.
  transition(state, "implement", implementation);
  const repo = InspectionSchema.parse(
    await deps.gitOperation(context, {
      action: "prepare",
      ...implementation,
      issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
    }),
  );
  return saveState(
    context,
    "implement",
    transition(state, "implement", {
      worktree: repo.worktree,
      branch: repo.branch,
    }),
  );
}

/** Why drive stopped on a changed Agenda item instead of refreshing it. */
function requirementsChangedReason(
  state: LifecycleState,
  impact: ReturnType<typeof refreshImpact>,
  authorizationHandoffId?: string,
): string {
  if (authorizationHandoffId) {
    return `Agenda requirements changed during ${state.phase}; automatic refresh would discard the user's revision authorization for handoff ${authorizationHandoffId}, and refresh refuses while that authorization is reserved. Present the changes; with the user's direction run rollback to triage (it records the authorization's request as planning feedback and supersedes the reservation) then drive to re-plan, or restore the previous Agenda text to use the authorization.`;
  }
  if (["merged", "done"].includes(state.phase)) {
    // Completion only accepts the requirements the merge was reviewed against.
    return `Agenda requirements changed after merge; completion only accepts the requirements the merged work was reviewed against. Present the changes; restore the previous Agenda text to ${
      state.phase === "merged"
        ? "complete the issue"
        : "keep the recorded completion"
    }, or with the user's direction run rollback to triage then drive to re-plan against the new requirements.`;
  }
  if (!impact.refreshable) {
    return "Agenda requirements changed during an active merge attempt. Repair the active merge attempt before refreshing its issue.";
  }
  const when = ["approved", "implementing", "ready"].includes(state.phase)
    ? "after plan approval"
    : `during ${state.phase}`;
  return `Agenda requirements changed ${when}. Refresh restarts planning and invalidates: ${
    impact.invalidates.join("; ") || "no recorded authorizations"
  }. Present the changes and the invalidated approvals; with the user's direction run refresh then drive, or restore the previous Agenda text.`;
}

/**
 * The completed implementation report that still describes the current plan,
 * rollback, requirements and worktree, if any. The only state an implementer
 * can change is the endpoint of a recorded repair.
 */
async function currentImplementation(
  context: IssueAgentContext,
  candidate: Task,
  state: LifecycleState,
): Promise<Task | undefined> {
  if (
    candidate.status !== "completed" ||
    candidate.evidence?.payload.role !== "implement"
  ) return undefined;
  const next = candidate.next ?? await withBefore(context, candidate).then(
    (task) => task.before,
    () => undefined,
  );
  if (
    !next || next.plan?.version !== state.plan?.version ||
    next.rollbackId !== state.rollbackId ||
    next.issue.digest !== state.issue.digest ||
    next.implementation?.worktree !== state.implementation?.worktree ||
    (state.codeReview &&
      implementationEvidence(candidate).commit !== reviewedHead(state))
  ) return undefined;
  return candidate;
}

/** The completed task drive would reuse for this state, even after a discarded review. */
export function matchingImplementation(
  state: LifecycleState,
  assignment: Task | undefined,
  driver: z.infer<typeof DriverSchema>,
): Task | undefined {
  const implementation = assignment?.role === "implement"
    ? assignment
    : driver.implementation;
  return implementation?.status === "completed" &&
      taskNextDigest(implementation) === stateDigest(state)
    ? implementation
    : undefined;
}

/** Shared by drive and repair before the first technical review of this commit. */
export function freshReviewRoute(
  state: LifecycleState,
  repo: z.infer<typeof InspectionSchema>,
  assignment: Task | undefined,
  driver: z.infer<typeof DriverSchema>,
  recovery: z.infer<typeof RecoverySchema> | undefined,
):
  | { role: "implement" }
  | { role: "review_code"; implementation?: Task }
  | { role: "blocked"; reason: string } {
  const binding = state.implementation!;
  const repaired = state.reviewDecisions?.at(-1)?.result;
  if (
    repaired && repo.clean && repo.head === repaired.commit &&
    binding.head === repaired.commit
  ) return { role: "review_code" };
  if (
    recovery?.status === "completed" && recovery.id === state.rollbackId &&
    recovery.step === "review_code" &&
    // Refresh and new plans keep the rollback ID, but not its scope.
    recovery.next.plan?.version === state.plan!.version &&
    // A later repair sets lastFailure and needs an implementer.
    !state.lastFailure
  ) return { role: "review_code" };
  const adopted = adoptedPlan(state);
  if (adopted && binding.head === adopted.commit) {
    // Repair, refresh and rollback clear the adoption's head binding.
    if (!repo.clean || repo.head !== adopted.commit) {
      return {
        role: "blocked",
        reason:
          `Adopted work changed since commit ${adopted.commit} was recorded: commit the intended changes in ${binding.worktree}, then rollback to review_code and drive to review the new commit`,
      };
    }
    return { role: "review_code" };
  }
  const implementation = matchingImplementation(state, assignment, driver);
  if (implementation) {
    // An unusable receipt blocks review but cannot prevent reason-only repair.
    let evidence;
    try {
      evidence = implementationEvidence(implementation);
    } catch (error) {
      return {
        role: "blocked",
        reason: error instanceof Error ? error.message : String(error),
      };
    }
    if (!repo.clean || repo.head !== evidence.commit) {
      return {
        role: "blocked",
        reason:
          "Implementation evidence is stale for the current worktree commit",
      };
    }
    return { role: "review_code", implementation };
  }
  return { role: "implement" };
}

/** The caller owns the issue lock. Helpers here deliberately do not acquire it again. */
async function drive(
  input: z.infer<typeof DriveInputSchema>,
  context: IssueAgentContext,
  dependencies: IssueAgentDependencies,
  bootstrap: ReturnType<typeof bootstrapSession>,
) {
  const handles: Handle[] = [];
  // Automatic recovery allowances last for this invocation only.
  const budget = new RecoveryBudget(
    dependencies.monotonicNow ?? (() => performance.now()),
  );
  const rawDriver = await context.readResource("driver");
  let driver = DriverSchema.parse(rawDriver ?? {});

  async function task() {
    const raw = await context.readResource("agent-task");
    return raw == null ? undefined : AgentTaskSchema.parse(raw);
  }
  /**
   * The repair decision drive records under the user's standing auto-repair
   * request, or why the user must decide instead.
   */
  function autoRepairDecision(state: LifecycleState): {
    decided?: LifecycleState;
    reason?: string;
  } {
    if (!driver.autoRepair) return {};
    const { bound, rounds } = autoRepairUsage(driver.autoRepair, state);
    const limit = bound?.maxRounds ?? LEGACY_AUTO_REPAIR_ROUNDS;
    if (rounds >= AUTO_REPAIR_ROUNDS || (bound && rounds >= limit)) {
      return {
        reason:
          `Auto-repair stopped after ${rounds} rounds. Present remaining risks and prior attempts. ` +
          (rounds < AUTO_REPAIR_ROUNDS
            ? "The saved request covers two rounds. A third automatic round requires explicit renewal by the user"
            : "Further repairs need the user's selection for these findings. Do not replay a blanket instruction as a new decision"),
      };
    }
    if (!bound) {
      return {
        reason:
          "The auto-repair request covered earlier requirements, plan or rollback; renew it with drive --auto-repair",
      };
    }
    const pending = pendingReviewFindings(state);
    const reopened = pending.filter((f) => f.finding.reopening);
    if (reopened.length) {
      return {
        reason: `Auto-repair needs your direction on reopened findings: ${
          reopened.map((f) => `${f.role}/${f.findingId}`).join(", ")
        }`,
      };
    }
    if (contestedRepairs(state).length) {
      return {
        reason:
          "A disputed or unresolved repair needs a decision on scope before another attempt",
      };
    }
    const decision: z.input<typeof ActionSchemas.decide_review> = {
      id: dependencies.id(),
      reviewFingerprint: codeReviewFingerprint(state),
      request: bound.request,
      repair: pending.map(({ role, findingId }) => ({ role, findingId })),
      ignore: [],
      source: "auto_repair",
    };
    return {
      decided: transition(
        { ...state, automaticRepairRounds: rounds },
        "decide_review",
        decision,
      ),
    };
  }
  // Keep worker evidence at its real source commit. A pure replay changes
  // only the checkout we must verify and authorize. Never carry a test pass.
  async function carryCleanReplay(
    state: LifecycleState,
    repo: z.infer<typeof InspectionSchema>,
  ) {
    const binding = state.implementation;
    if (
      bootstrap || state.attempt || !repo.clean || !binding ||
      repo.branch !== binding.branch || repo.head === reviewedHead(state) ||
      state.verification?.status === "failed"
    ) return false;
    const next = structuredClone(state);
    const source = state.repairReviewBase;
    if (source && !state.codeReview) {
      if (source.result !== repo.head) return false;
      for (const role of ["review_code", "review_ux"] as const) {
        const archived = state.reviewHistory?.findLast((h) =>
          h.role === role && h.issueDigest === state.issue.digest &&
          h.generation === planningGeneration(state) &&
          h.rollbackId === state.rollbackId
        );
        if (
          !archived || archived.fingerprint !== source[role] ||
          implementationReviewFingerprint(state, role, archived.review) !==
            source[role]
        ) return false;
        if (role === "review_code" && "steps" in archived.review) {
          next.codeReview = archived.review;
        }
        if (role === "review_ux" && "assessment" in archived.review) {
          next.uxReview = archived.review;
        }
      }
      if (!next.codeReview || !next.uxReview) return false;
      if (source.reviewReplay) next.reviewReplay = source.reviewReplay;
      next.implementation!.head = reviewedHead(next);
    }
    const code = next.codeReview, ux = next.uxReview;
    if (
      !code?.baseline || !canReplayReviews(next) || !state.plan?.checks ||
      code.commit === repo.head
    ) return false;
    const prove = async (baseline: GitBaseline) =>
      z.object({ replay: ReviewReplay.optional() }).parse(
        await dependencies.gitOperation(context, {
          action: "review-rebase",
          worktree: binding.worktree,
          branch: binding.branch,
          head: repo.head,
          previous: baselineIdentity(baseline),
        }),
      ).replay;
    next.reviewReplay = await prove(code.baseline);
    if (!next.reviewReplay) return false;
    if (ux && ux.commit !== code.commit) {
      const proof = ux.baseline && await prove(ux.baseline);
      if (!proof) return false;
      next.reviewReplay.ux = proof;
    }
    next.implementation!.head = repo.head;
    if (!hasCurrentCodeReview(next)) return false;
    requireReviewCheckout(
      await dependencies.inspect(context, binding.worktree),
      binding,
      repo.head,
    );
    await requireUnfenced(context, state, dependencies.gitOperation);
    // A pending UX delta still needs the failed gate and its repair receipt.
    if (ux) delete next.repairReviewBase;
    delete next.verification;
    delete next.mergeAuthorization;
    next.phase = "implementing";
    if (!state.codeReview || state.phase === "ready") {
      requireCurrentReviews(next, repo.head);
    }
    handles.push(
      ...(await saveState(context, "review_rebase", next)).dataHandles,
    );
    return true;
  }

  // The handoff this invocation returns, so its parallel review can be updated.
  let published: {
    value: Omit<Handoff, "presentation">;
    state: LifecycleState;
    output: { dataHandles: Handle[] };
  } | undefined;
  async function publish(
    value: Omit<Handoff, "presentation">,
    state: LifecycleState,
  ) {
    const result = HandoffSchema.parse({
      ...value,
      presentation: present(
        value,
        state,
        context.definition.name,
        bootstrap,
        autoRepairUsage(driver.autoRepair, state).rounds,
      ),
    });
    // Publish the handle even when cached so this invocation returns a concrete result.
    handles.push(await context.writeResource("handoff", "handoff", result));
    context.logger.info("{handoff}", { handoff: result.presentation });
    // Swamp requires unique output names even when a foreground invocation has
    // written several versions of state, driver and agent-task along the way.
    const output = published?.output ?? { dataHandles: [] };
    output.dataHandles = uniqueHandles(handles);
    published = { value, state, output };
    return output;
  }

  async function handoff(
    decision: Handoff["decision"],
    reason: string,
    extra: Pick<Handoff, "requirementsChange"> = {},
    reusable = decision !== "blocked",
  ) {
    const state = await loadState(context);
    const assignment = await task();
    const rawRecovery = await context.readResource("recovery");
    const recovery = rawRecovery == null
      ? undefined
      : RecoverySchema.parse(rawRecovery);
    const raw = await context.readResource("handoff");
    const cached = raw == null ? undefined : HandoffSchema.parse(raw);
    const waiting = await parallelReview(context);
    const parallelRef = waiting && waiting.id !== assignment?.id
      ? await besideReference(waiting)
      : undefined;
    const implementation = driver.implementation &&
      await currentImplementation(context, driver.implementation, state);
    const delivered = implementation && implementationEvidence(implementation);
    const implementationRef = implementation && delivered
      ? {
        id: implementation.id,
        commit: delivered.commit,
        summary: delivered.summary,
      }
      : undefined;
    let value: Omit<Handoff, "presentation">;
    if (
      reusable && cached?.status === "current" &&
      cached.decision === decision && cached.reason === reason &&
      handoffMatchesState(cached, state) && !cached.state &&
      handoffAssignmentId(cached) === assignment?.id &&
      JSON.stringify(cached.parallelRef) === JSON.stringify(parallelRef) &&
      cached.recoveryId === recovery?.id &&
      JSON.stringify(cached.implementationRef) ===
        JSON.stringify(implementationRef)
    ) {
      value = cached;
    } else {
      value = {
        id: ["authorize_closeout", "resume_closeout"].includes(decision) &&
            state.closeout
          ? state.closeout.offerId
          : dependencies.id(),
        status: "current" as const,
        decision,
        reason,
        createdAt: dependencies.now(),
        ...handoffStateFields(state),
        ...(decision !== "blocked" && state.codeReview &&
            hasCurrentCodeReview(state)
          ? { codeReviewFingerprint: codeReviewFingerprint(state) }
          : {}),
        ...(state.planReview
          ? { reviewFingerprint: reviewFingerprint(state) }
          : {}),
        ...(assignment
          ? {
            assignmentRef: {
              id: assignment.id,
              role: assignment.role,
              behaviorName: assignment.behaviorName,
            },
          }
          : {}),
        ...(parallelRef ? { parallelRef } : {}),
        ...(implementationRef ? { implementationRef } : {}),
        ...(recovery ? { recoveryId: recovery.id } : {}),
        ...(decision === "authorize_plan_revision"
          ? { proposedPlanVersion: state.planVersion + 1 }
          : {}),
        ...(state.plan ? { planVersion: state.plan.version } : {}),
        ...(state.codeReview ? { commit: reviewedHead(state) } : {}),
        ...extra,
      };
    }
    return await publish(value, state);
  }

  // Ordinary timeouts observed by this invocation for the current task.
  let timeouts:
    | { taskId: string; rounds: number; stalled: number }
    | undefined;
  /** Log why observation continues; stop after a bounded background-only stall. */
  async function ordinaryTimeoutHandoff(assignment: Task) {
    const progress = timeouts?.taskId === assignment.id
      ? timeouts
      : { taskId: assignment.id, rounds: 0, stalled: 0 };
    const diagnosis = await timeoutDiagnosis(context, assignment);
    progress.rounds++;
    progress.stalled = diagnosis.backgroundOnly ? progress.stalled + 1 : 0;
    timeouts = progress;
    const stalled = progress.stalled >= BACKGROUND_STALL_TIMEOUTS;
    context.logger.info(
      `${
        stalled ? "Stopped observing" : "Continuing original"
      } pane task {task} after ordinary wait timeout {rounds}: phase {phase}, agent state {agentState}, background tasks {backgroundTasks}, submission accepted {submissionAccepted}`,
      {
        task: assignment.id,
        role: assignment.role,
        rounds: progress.rounds,
        stalledRounds: progress.stalled,
        phase: diagnosis.phase,
        agentState: diagnosis.agentState ?? "unknown",
        backgroundTasks: diagnosis.backgroundTasks,
        submissionAccepted: !!diagnosis.receipt,
      },
    );
    if (!stalled) return undefined;
    const evidence = diagnosis.receipt!.payload;
    const stall = {
      taskId: assignment.id,
      role: assignment.role,
      ...(diagnosis.paneId ? { paneId: diagnosis.paneId } : {}),
      backgroundTasks: diagnosis.backgroundTasks,
      ...(evidence.role === "implement" ||
          evidence.role === "implement_review_fixes"
        ? { commit: evidence.evidence.commit }
        : {}),
      rounds: progress.stalled,
      observedAt: dependencies.now(),
      child: {
        phase: diagnosis.phase as "waiting" | "background",
        ...(diagnosis.child.outcome
          ? { outcome: diagnosis.child.outcome }
          : {}),
        updatedAt: diagnosis.child.updatedAt,
      },
    };
    driver = { ...driver, backgroundStall: stall };
    handles.push(await context.writeResource("driver", "driver", driver));
    return await handoff("blocked", backgroundStallReason(stall), {}, true);
  }

  // The UX review this invocation observes while the technical review runs.
  let beside: {
    id: string;
    waiting: boolean;
    stop: () => void;
    done: Promise<void>;
  } | undefined;
  let besideFailure: { id: string; error: unknown } | undefined;
  function besideReference(task: Task) {
    return parallelReference(
      context,
      task,
      beside?.id === task.id && beside.waiting,
      besideFailure?.id === task.id ? besideFailure.error : undefined,
    );
  }
  /**
   * Observes the UX reviewer alongside the technical one. A failure is logged
   * and named in a blocked technical handoff. Once the review moves to
   * agent-task, drive observes it again and hands over its recovery commands.
   */
  function observeBeside(reviewer: Task, recover: boolean) {
    if (beside?.id === reviewer.id) return;
    let stopped = false;
    // A stop request can also arrive during the delay before a retry.
    const observe = (again: boolean) => () =>
      stopped
        ? Promise.resolve({ dataHandles: [] })
        : observeParallelReview(context, reviewer, dependencies, again);
    const done = settle(
      context,
      dependencies,
      budget,
      handles,
      reviewer,
      observe(recover),
      () => Promise.resolve(stopped ? { dataHandles: [] } : undefined),
      observe(true),
    ).then(() => {}, (error) => {
      if (context.signal.aborted) return;
      besideFailure = { id: reviewer.id, error };
      context.logger.info(
        "Parallel UX review {task} needs attention after the technical review: {error}",
        {
          task: reviewer.id,
          error: error instanceof Error ? error.message : String(error),
        },
      );
    });
    const observed = {
      id: reviewer.id,
      waiting: true,
      stop: () => {
        stopped = true;
      },
      done: done.finally(() => {
        observed.waiting = false;
      }),
    };
    beside = observed;
  }
  /** Stops renewing the UX observation and waits for the current one to end. */
  async function stopBeside() {
    const observed = beside;
    beside = undefined;
    if (!observed) return;
    observed.stop();
    if (observed.waiting && !context.signal.aborted) {
      context.logger.info(
        "Waiting for the current observation of parallel UX review {task} to end, at most {seconds}s",
        { task: observed.id, seconds: driver.agent?.timeoutSeconds },
      );
    }
    await observed.done;
  }
  /** Republishes the handoff if the UX review ended differently than it says. */
  async function updateParallelReference() {
    const waiting = published?.value.parallelRef &&
      await parallelReview(context);
    if (!published || !waiting || context.signal.aborted) return;
    const parallelRef = await besideReference(waiting);
    if (
      JSON.stringify(parallelRef) ===
        JSON.stringify(published.value.parallelRef)
    ) return;
    await publish({ ...published.value, parallelRef }, published.state);
  }
  /** The UX review to run beside this technical one, if their scopes allow it. */
  async function reviewerBeside(
    technical: Task,
    state: LifecycleState,
    head: string | undefined,
  ) {
    const waiting = await parallelReview(context);
    if (waiting && reviewsTogether(state, technical, waiting)) {
      return { task: waiting, recover: true };
    }
    if (waiting) {
      handles.push(...await retireParallelReview(context, technical.id));
      context.logger.info(
        "Parallel UX review {task} covers a different commit or base. Inspect and close its pane; its evidence can no longer be imported",
        { task: waiting.id },
      );
    }
    const baseline = technical.continuity?.baseline;
    if (!baseline) return undefined;
    const next = await prepareTask(
      context,
      { ...driver.agent!, role: "review_ux" },
      state,
      dependencies,
      false,
      head,
      baseline,
    );
    if (!reviewsTogether(state, technical, next)) return undefined;
    handles.push(await reserveParallelReview(context, next));
    return { task: next, recover: false };
  }

  try {
    const rawRecovery = await context.readResource("recovery");
    let recovery = rawRecovery == null
      ? undefined
      : RecoverySchema.parse(rawRecovery);
    let currentTask = recovery?.status === "pending" ? undefined : await task();
    const requestedControl = input.control ?? input.agent?.control;
    if (requestedControl) {
      // Persist the selection before recovery or assignment adoption can be interrupted.
      const controlRecoveryId = recovery?.replacement &&
          (recovery.status === "pending" ||
            currentTask?.id === recovery.replacement.id)
        ? recovery.id
        : undefined;
      if (
        driver.control?.session !== requestedControl.session ||
        driver.control.paneId !== requestedControl.paneId ||
        driver.control.paneRef !== requestedControl.paneRef ||
        driver.controlRecoveryId !== controlRecoveryId
      ) {
        driver.control = requestedControl;
        driver.controlRecoveryId = controlRecoveryId;
        handles.push(await context.writeResource("driver", "driver", driver));
      }
    }
    if (recovery?.status === "pending") {
      // The rollback's own recorded request is the authority. Finish it before
      // reading the task and state, so the driver follows the replacement and
      // any revision approval is checked against the post-recovery handoff.
      // finishRecovery takes no lock; resume_rollback.execute would nest it.
      context.logger.info(
        "Completing saved rollback {id} to {step} (recorded request: {request}); no new authorization is inferred",
        { id: recovery.id, step: recovery.step, request: recovery.request },
      );
      try {
        handles.push(
          ...(await finishRecovery(context, recovery, dependencies))
            .dataHandles,
        );
      } catch (error) {
        throw new Error(
          `Rollback is incomplete (recovery ${recovery.id} to ${recovery.step}): ${
            error instanceof Error ? error.message : error
          }. Rerunning drive retries the saved intent; a new explicit rollback may supersede it.`,
        );
      }
      recovery = RecoverySchema.parse(await context.readResource("recovery"));
      currentTask = await task();
    }
    let control = driver.control;
    const state = await loadState(context);
    const savedAgent = driver.agent ?? currentTask?.config;
    if (input.agent) {
      // A complete explicit provider selection keeps its existing replacement
      // semantics. Session/launch-only inputs inherit the issue or driver choice.
      const inherited = input.agent.kind
        ? {}
        : driver.agent ?? (currentTask
          ? Settings.strip().parse(currentTask.config)
          : state.workerAgent);
      const session = input.agent.session ?? driver.agent?.session ??
        control?.session ??
        currentTask?.config.session;
      if (!session) {
        throw new Error(
          "Worker session is required; run drive from a controlling Yinz pane or supply agent.session and control identity",
        );
      }
      const requestedAgent = Settings.parse({
        ...inherited,
        ...input.agent,
        session,
      });
      if (currentTask && ["running", "applying"].includes(currentTask.status)) {
        const {
          cwd: _cwd,
          control: _control,
          stackWorkers: _stackWorkers,
          paneMetadata: _paneMetadata,
          ...original
        } = currentTask.config;
        const { control: _inputControl, ...requested } = requestedAgent;
        if (
          JSON.stringify(Settings.parse(original)) !==
            JSON.stringify(requested)
        ) {
          throw new Error(
            "Unresolved work must resume with its original session/provider settings; use an explicitly requested restart to replace it",
          );
        }
      }
      const selectedControl = control ?? requestedAgent.control ??
        driver.agent?.control ??
        currentTask?.config.control;
      driver.agent = {
        ...requestedAgent,
        ...(selectedControl ? { control: selectedControl } : {}),
      };
      if (currentTask) driver.assignmentId = currentTask.id;
    } else if (
      currentTask &&
      (!driver.agent || currentTask.id !== driver.assignmentId) &&
      // A saved revision may not have reached the agent-task write yet. Keep
      // its selected settings instead of adopting the preceding review's config.
      !(driver.assignmentId === driver.revisionAuthorization?.assignment.id &&
        currentTask.id ===
          driver.revisionAuthorization?.previousAssignmentId) &&
      !(driver.assignmentId === driver.automaticRevision?.assignment.id &&
        currentTask.id === driver.automaticRevision?.previousAssignmentId)
    ) {
      const {
        cwd: _cwd,
        stackWorkers: _stackWorkers,
        paneMetadata: _paneMetadata,
        ...original
      } = currentTask.config;
      driver.agent = Settings.parse(original);
      driver.assignmentId = currentTask.id;
      // A restart can move both worker and controller to a new session.
      if (
        recovery?.replacement?.id === currentTask.id &&
        driver.controlRecoveryId !== recovery.id &&
        original.control
      ) {
        control = original.control;
        driver.control = control;
      }
    }
    if (!driver.agent && state.workerAgent) {
      const session = control?.session;
      if (!session) {
        throw new Error(
          "Worker session is required; run drive from a controlling Yinz pane or supply agent.session and control identity",
        );
      }
      driver.agent = Settings.parse({ ...state.workerAgent, session });
    }
    // Placement applies only to future launches; never rewrite an active task.
    if (driver.agent && control) {
      const previousAgent = input.agent ? savedAgent : driver.agent;
      const previous = previousAgent?.control;
      const followsController = control.paneRef &&
        previous?.paneRef === control.paneRef &&
        previous.session === previousAgent?.session && !input.agent?.session;
      driver.agent = {
        ...driver.agent,
        session: followsController ? control.session : driver.agent.session,
        control,
      };
    }
    if (input.revisionApproval) {
      const approval = input.revisionApproval;
      const state = await loadState(context);
      const fresh = await dependencies.readAgenda(
        state.issue.workspace,
        state.issue.itemId,
      );
      if (fresh.digest !== state.issue.digest) {
        throw new Error(
          "Agenda requirements changed; refresh before authorizing a revision",
        );
      }
      const authorization = driver.revisionAuthorization;
      const current = stateDigest(state);
      const retry = authorization?.handoffId === approval.handoffId &&
        authorization.request === approval.request &&
        authorization.recoveryId === recovery?.id &&
        ((currentTask?.id === authorization.previousAssignmentId &&
          taskBeforeDigest(authorization.assignment) === current) ||
          (currentTask?.id === authorization.assignment.id &&
            ["running", "applying", "completed"].includes(currentTask.status) &&
            (taskBeforeDigest(currentTask) === current ||
              taskNextDigest(currentTask) === current)));
      if (!retry) {
        const raw = await context.readResource("handoff");
        const proposal = raw == null ? undefined : HandoffSchema.parse(raw);
        if (
          proposal?.id !== approval.handoffId ||
          proposal.status !== "current" ||
          proposal.decision !== "authorize_plan_revision" ||
          !handoffMatchesState(proposal, state) ||
          handoffAssignmentId(proposal) !== currentTask?.id ||
          proposal.recoveryId !== recovery?.id ||
          proposal.proposedPlanVersion !== state.planVersion + 1
        ) {
          throw new Error(
            "Revision approval requires the current authorize_plan_revision handoff; this approval is stale or has the wrong handoff type",
          );
        }
        if (!driver.agent) {
          throw new Error(
            "Select agent settings before authorizing a revision",
          );
        }
        const assignment = await prepareTask(
          context,
          { ...driver.agent, role: "plan", request: approval.request },
          state,
          dependencies,
        );
        driver.revisionAuthorization = {
          ...approval,
          createdAt: dependencies.now(),
          assignment: persistedTask(assignment),
          ...(currentTask ? { previousAssignmentId: currentTask.id } : {}),
          ...(recovery ? { recoveryId: recovery.id } : {}),
        };
      }
    }
    if (input.autoRepair && "withdraw" in input.autoRepair) {
      const { autoRepair: _withdrawn, ...rest } = driver;
      driver = rest;
    } else if (input.autoRepair) {
      driver.autoRepair = {
        request: input.autoRepair.request,
        createdAt: dependencies.now(),
        issueDigest: state.issue.digest,
        generation: planningGeneration(state),
        planVersion: 0,
        ...(state.rollbackId ? { rollbackId: state.rollbackId } : {}),
        rounds: autoRepairUsage(driver.autoRepair, state).rounds,
        maxRounds: AUTO_REPAIR_ROUNDS,
      };
    }
    bindAutoRepair(driver.autoRepair, state);
    // Persist the authorization and exact assignment together before dispatch.
    handles.push(await context.writeResource("driver", "driver", driver));

    while (true) {
      context.signal.throwIfAborted();
      const assignment = await task();
      // The driver can reserve the next assignment before its task write succeeds.
      if (
        driver.controlRecoveryId &&
        (driver.controlRecoveryId !== recovery?.id ||
          assignment?.id !== recovery.replacement?.id)
      ) {
        delete driver.controlRecoveryId;
        handles.push(await context.writeResource("driver", "driver", driver));
      }
      const stall = driver.backgroundStall;
      if (stall) {
        // Re-present the bounded stall only while nothing has observed the child
        // since; a later resume-agent outcome supersedes it.
        const child = stall.taskId === assignment?.id &&
            assignment.status === "running" && !assignment.acceptance
          ? await childState(context, assignment).catch(() => undefined)
          : undefined;
        if (
          assignment && child && child.phase === stall.child.phase &&
          child.outcome === stall.child.outcome &&
          child.updatedAt === stall.child.updatedAt &&
          await acceptedEvidence(context, assignment).then(
            () => true,
            () => false,
          )
        ) {
          return await handoff(
            "blocked",
            backgroundStallReason(stall),
            {},
            true,
          );
        }
        const { backgroundStall: _superseded, ...rest } = driver;
        driver = rest;
        handles.push(await context.writeResource("driver", "driver", driver));
      }
      if (
        assignment &&
        ((assignment.status === "completed" &&
          assignment.cleanup === "pending") ||
          ["running", "applying"].includes(assignment.status))
      ) {
        driver = { ...driver, assignmentId: assignment.id };
        handles.push(await context.writeResource("driver", "driver", driver));
        const reviewer = assignment.role === "review_code"
          ? await parallelReview(context)
          : undefined;
        if (reviewer) observeBeside(reviewer, true);
        const stalled = await settle(
          context,
          dependencies,
          budget,
          handles,
          assignment,
          () => resumeTask(context, dependencies),
          ordinaryTimeoutHandoff,
        );
        if (stalled) return stalled;
        continue;
      }

      const state = await loadState(context);
      // The technical review is settled. Let the current UX wait end, then
      // continue in the task slot.
      await stopBeside();
      const advanced = await advanceParallelReview(context, state);
      if (advanced.length) {
        handles.push(...advanced);
        continue;
      }
      // Automatic completion can complete the Agenda item and stop before
      // saving `done`; completeAgenda is idempotent, so a merged issue may
      // already be completed in Agenda.
      const fresh = await dependencies.readAgenda(
        state.issue.workspace,
        state.issue.itemId,
        state.phase === "merged" || state.phase === "done",
      );
      if (fresh.digest !== state.issue.digest) {
        const impact = refreshImpact(state, fresh);
        // Only a human revision authorization reserved for this exact state
        // can be voided before approval. Any running agent-task has already
        // been resolved above, and refresh makes automatic reservations
        // inapplicable because their `before` no longer matches.
        const authorization = driver.revisionAuthorization;
        const unspent = !!authorization &&
          taskBeforeDigest(authorization.assignment) === stateDigest(state);
        if (impact.automatic && !unspent) {
          await requireUnfenced(context, state, dependencies.gitOperation);
          const refreshed = refreshIssue(state, fresh);
          context.logger.info(
            "Agenda requirements changed during {phase} before any approval; refreshing to planning generation {generation}: {changes}",
            {
              phase: state.phase,
              generation: refreshed.planningContext!.generation,
              changes: impact.changes.join("; "),
            },
          );
          // refreshIssue is deterministic, so a retry after a partial write
          // reuses this event; the generation keeps an A->B->A->B history distinct.
          handles.push(
            ...(await saveState(
              context,
              "refresh",
              refreshed,
              `event-refresh-${state.issue.digest.slice(0, 16)}-${
                fresh.digest.slice(0, 16)
              }-g${refreshed.planningContext!.generation}`,
            )).dataHandles,
          );
          continue;
        }
        return await handoff(
          "blocked",
          requirementsChangedReason(
            state,
            impact,
            unspent ? authorization!.handoffId : undefined,
          ),
          {
            requirementsChange: {
              previousDigest: state.issue.digest,
              digest: fresh.digest,
              changes: impact.changes,
              invalidates: impact.invalidates,
            },
          },
        );
      }
      let role: z.infer<typeof AgentInputSchema>["role"];
      let expectedReviewHead: string | undefined;
      if (state.phase === "triaging" || state.phase === "classified") {
        role = "plan";
      } else if (state.phase === "planning") {
        if (!state.plan) role = "plan";
        else if (
          !state.planReview ||
          state.planReview.planVersion !== state.plan.version
        ) role = "review_plan";
        else if (blockingPlanFindings(effectivePlanFindings(state)).length) {
          if (state.plan.constraints) {
            return await handoff(
              "approve_plan",
              "The correctness pass left unresolved findings. Resolve them or explicitly defer them before implementation.",
            );
          }
          role = "plan";
        } else {
          return await handoff(
            "approve_plan",
            "Explicit approval of this reviewed plan is required before implementation",
          );
        }
      } else if (state.phase === "approved") {
        // The recorded worker worktree, or the implementation a rollback kept,
        // determines the binding; the plan approval is already recorded.
        if (
          (state.workerWorktree || state.implementation) &&
          !state.closeout?.authorizedRequest
        ) {
          const adopted = await adoptWorkerWorktree(
            context,
            state,
            {},
            dependencies,
          );
          handles.push(...adopted.dataHandles);
          const implementation = (await loadState(context)).implementation!;
          context.logger.info(
            "Adopted worker worktree {worktree} on branch {branch} for the approved plan",
            implementation,
          );
          continue;
        }
        return await handoff(
          "prepare_worktree",
          state.closeout?.authorizedRequest
            ? "Closeout may have removed the recorded worktree; deliberately select a new worktree with implement, then drive"
            : "Prepare or adopt the issue worktree with implement, then drive the approved plan",
        );
      } else if (state.phase === "implementing") {
        if (
          !state.plan || state.approval?.planVersion !== state.plan.version ||
          !state.implementation
        ) {
          throw new Error(
            "Implementation requires explicit approval of the current plan and a prepared worktree",
          );
        }
        const repo = await dependencies.inspect(
          context,
          state.implementation.worktree,
        );
        if (repo.branch !== state.implementation.branch) {
          throw new Error("Issue worktree branch changed");
        }
        if (state.codeReview) {
          const atReview = repo.clean && repo.head === reviewedHead(state);
          if (!atReview && await carryCleanReplay(state, repo)) continue;
          const gate = implementationMergeGate(state, { pin: bootstrap?.pin });
          // A check that dirtied or moved the worktree makes the review look
          // stale. Its recorded failure is the actionable explanation.
          if (
            (!atReview && gate.kind !== "failed") ||
            state.codeReview.planVersion !== state.plan.version
          ) {
            throw new Error(
              "Code review evidence is stale for the current worktree commit",
            );
          }
          requireCurrentCodeReview(
            state,
            atReview ? repo.head : reviewedHead(state),
          );
          // Selected repairs go straight to a worker: legacy repair plans,
          // approved or not, are guidance only.
          if (activeReviewFix(state)) {
            role = "implement_review_fixes";
          } else if (!state.uxReview) {
            role = "review_ux";
          } else if (pendingReviewFindings(state).length) {
            const { decided, reason } = autoRepairDecision(state);
            if (decided) {
              driver = {
                ...driver,
                autoRepair: {
                  ...driver.autoRepair!,
                  rounds: automaticRepairCount(decided),
                },
              };
              handles.push(
                ...(await saveState(context, "decide_review", decided))
                  .dataHandles,
                await context.writeResource("driver", "driver", driver),
              );
              continue;
            }
            return await handoff(
              "address_review_findings",
              "Present technical and UX findings together and ask which to repair or ignore before continuing" +
                (reason ? `. ${reason}` : ""),
            );
          } else {
            requireCurrentReviews(
              state,
              atReview ? repo.head : reviewedHead(state),
            );
            requireReviewAcceptance(state);
            if (gate.kind === "legacy" && gate.failedPreliminary) {
              return await handoff(
                "blocked",
                "Resolve failed verification, then obtain fresh review evidence",
              );
            }
            if (gate.kind === "legacy" && bootstrap) {
              return await handoff(
                "blocked",
                "Guarded verification requires structured checks in the approved plan",
              );
            }
            if (gate.kind === "unverified") {
              // Deterministic and authorization-free. Run inline: this method
              // already holds the issue lock that a nested method would need.
              await requireUnfenced(context, state, dependencies.gitOperation);
              handles.push(
                ...(await runVerification(
                  context,
                  state,
                  dependencies,
                  bootstrap,
                ))
                  .dataHandles,
              );
              continue;
            }
            if (gate.kind === "failed") {
              const { verification } = gate;
              const failures = verificationFailureItems(
                verification,
                (log) => checkLogQuery(context.definition.name, log),
              );
              const staleBase = (verification.baseline ?? []).some((check) =>
                  check.status === "failed"
                )
                ? ". Baseline checks ran at the un-rebased reviewed commit: a baseline failure in code this branch did not change can come from its older base, and the repaired worker rebases onto local main when main already fixes it"
                : "";
              return await handoff(
                "blocked",
                `Verification ${verification.id} failed at ${verification.commit}: ${
                  failures.join("; ")
                }. ${
                  bootstrap
                    ? "Inspect the scoped check logs and use pinned verify to rerun after resolving an environment failure at this commit"
                    : "Run repair (no input needed: the recorded failures become lastFailure for the implementation worker; add a reason only for context the logs lack), or rerun verify explicitly for an environment failure at this same commit"
                }${staleBase}${
                  atReview
                    ? ""
                    : ". The worktree is no longer clean at the reviewed commit: obtain review of its new commit, or restore the reviewed commit before rerunning verify"
                }`,
              );
            }
            return await handoff(
              "authorize_merge",
              "Explicit merge authorization for this reviewed commit is required; plan approval does not authorize merging",
            );
          }
        } else {
          const route = freshReviewRoute(
            state,
            repo,
            assignment,
            driver,
            recovery,
          );
          if (route.role === "blocked") throw new Error(route.reason);
          role = route.role;
          if (route.role === "review_code") {
            const head = repo.head;
            if (!repo.clean) {
              throw new Error(
                "Commit implementation changes before requesting code review",
              );
            }
            requireReviewCheckout(repo, state.implementation, head);
            if (route.implementation) {
              driver = {
                ...driver,
                implementation: persistedTask(route.implementation),
              };
              handles.push(
                await context.writeResource("driver", "driver", driver),
              );
              if (
                state.repairReviewBase && await carryCleanReplay(state, repo)
              ) continue;
            }
            const conflict = await preReviewConflict(
              context,
              dependencies,
              head,
            );
            if (conflict) {
              const current = await dependencies.inspect(
                context,
                state.implementation.worktree,
              );
              context.signal.throwIfAborted();
              requireReviewCheckout(current, state.implementation, head);
              return await handoff(
                "blocked",
                `${conflict}. Run repair (no input needed)`,
              );
            }
            expectedReviewHead = head;
          }
        }
      } else if (state.phase === "ready") {
        const pin = state.verification?.bootstrap?.pin;
        requireBootstrap(context, pin);
        if (
          !state.attempt && state.implementation &&
          state.codeReview?.baseline && !pin
        ) {
          const repo = await dependencies.inspect(
            context,
            state.implementation.worktree,
          );
          if (await carryCleanReplay(state, repo)) continue;
          requireReviewCheckout(
            repo,
            state.implementation,
            reviewedHead(state)!,
          );
        }
        if (state.attempt) {
          let raw: unknown;
          try {
            raw = await dependencies.gitOperation(context, {
              action: "receipt",
              attemptId: state.attempt.id,
            });
          } catch (error) {
            if (!pin) throw error;
            const diagnostic = await dependencies.gitOperation(context, {
              action: "bootstrap-status",
            });
            return await handoff(
              "blocked",
              `Guarded merge ${state.attempt.id} retained ${state.implementation?.worktree}. ` +
                `${
                  String(error)
                }. Inspect the pinned attempt before reconciliation. ` +
                JSON.stringify(diagnostic),
            );
          }
          if (z.object({ status: z.string() }).parse(raw).status === "merged") {
            handles.push(
              ...(await saveState(
                context,
                "reconcile_merge",
                transition(state, "merged", {
                  receipt: normalizeReceipt(raw, state),
                }),
              )).dataHandles,
            );
            continue;
          }
          if (pin) {
            return await handoff(
              "blocked",
              `Guarded merge ${state.attempt.id} retains ${state.implementation?.worktree}. ` +
                "Inspect its records and use explicit pinned integration to reconcile.",
            );
          }
        } else if (pin) {
          await requireUnfenced(context, state, dependencies.gitOperation);
        }
        requireCurrentReviews(state, state.mergeAuthorization?.commit);
        try {
          requireReviewAcceptance(state);
        } catch {
          if (state.attempt) {
            throw new Error(
              "Outstanding review findings need user direction; roll back to ready before deciding findings for this unlanded attempt",
            );
          }
          return await handoff(
            "address_review_findings",
            "Present outstanding technical and UX findings before proceeding with this legacy merge authorization",
          );
        }
        const failure = activeMergeFailure(state);
        if (failure) {
          return await handoff(
            "blocked",
            `${
              describeMergeFailure(failure)
            }. Read the log and run repair with the cause; treat a flake or timeout as a defect, not a reason to retry`,
          );
        }
        return await handoff(
          "integrate",
          pin
            ? "Merge authorization is recorded; start explicit pinned integration with the recorded scoped waiver"
            : state.approval?.focusedChecks
            ? "Merge authorization is recorded; integration will rerun the approved focused checks after rebase"
            : "Merge authorization is recorded; run merge with the required CI gate (a waiver requires its own explicit user request)",
        );
      } else if (state.phase === "merged") {
        if (await needsCorrectedOutcome(state, () => recovery)) {
          return await handoff(
            "summarize",
            "The recorded outcome was rolled back; compare the merge receipt with the requirements and record the corrected outcome",
          );
        }
        // Requirements were compared above: changed Agenda text never reaches
        // dispatch. Record the outcome, close the Agenda item.
        handles.push(
          ...(await completeIssue(
            context,
            state,
            automaticOutcome(state),
            dependencies,
          )).dataHandles,
        );
        continue;
      } else {
        if (
          state.closeout?.decision === "declined" ||
          (state.closeout?.git === "complete" &&
            ["closed", "absent"].includes(state.closeout.pane))
        ) {
          return await handoff(
            "complete",
            closeoutPresentation(state),
          );
        }
        if (state.closeout?.decision === "accepted") {
          return await handoff("resume_closeout", closeoutPresentation(state));
        }
        return await handoff(
          "complete",
          state.receipt?.bootstrapPin
            ? `Issue complete. Guarded worktree retained at ${state.receipt.worktree} for controller inspection.`
            : "Issue complete. Run closeout from the pane you want to close to remove the merged worktree and branch.",
        );
      }

      let next: Task;
      if (role === "plan" && legacyRevision(state)) {
        const authorization = driver.revisionAuthorization;
        const automatic = driver.automaticRevision;
        const applicable = (
          reservation: typeof automatic | typeof authorization,
        ) =>
          reservation && reservation.previousAssignmentId === assignment?.id &&
          reservation.recoveryId === recovery?.id &&
          taskBeforeDigest(reservation.assignment) === stateDigest(state);
        if (applicable(authorization)) next = authorization!.assignment;
        else if (applicable(automatic)) next = automatic!.assignment;
        else if (
          state.planReview &&
          blockingPlanFindings(effectivePlanFindings(state)).length &&
          !(state.planningContext?.automaticRevisionConsumed ??
            state.planVersion > 1) &&
          automatic?.generation !== planningGeneration(state)
        ) {
          if (!driver.agent) {
            throw new Error("Select agent settings before revising");
          }
          next = await prepareTask(
            context,
            { ...driver.agent, role },
            state,
            dependencies,
          );
          // Reserve the generation's allowance with the exact assignment in one write.
          // This survives failures before agent-task persistence and is never cleared by rollback.
          driver.automaticRevision = {
            generation: planningGeneration(state),
            assignment: persistedTask(next),
            ...(assignment ? { previousAssignmentId: assignment.id } : {}),
            ...(recovery ? { recoveryId: recovery.id } : {}),
          };
        } else {
          return await handoff(
            "authorize_plan_revision",
            "The automatic revision is unavailable; adjudicate supported findings or explicitly authorize one targeted revision and review",
          );
        }
      } else {
        if (!driver.agent) {
          throw new Error(
            "Select a running session and provider with drive {agent: {session, kind, ...}} before dispatching workers",
          );
        }
        next = await prepareTask(
          context,
          { ...driver.agent, role },
          state,
          dependencies,
          false,
          expectedReviewHead,
        );
      }
      const reviewer = role === "review_code"
        ? await reviewerBeside(next, state, expectedReviewHead)
        : undefined;
      driver = { ...driver, assignmentId: next.id };
      handles.push(await context.writeResource("driver", "driver", driver));
      if (reviewer) observeBeside(reviewer.task, reviewer.recover);
      const stalled = await settle(
        context,
        dependencies,
        budget,
        handles,
        next,
        () => runTask(context, next, dependencies),
        ordinaryTimeoutHandoff,
      );
      if (stalled) return stalled;
    }
  } catch (error) {
    context.signal.throwIfAborted();
    return await handoff(
      "blocked",
      error instanceof Error ? error.message : String(error),
    );
  } finally {
    // The handoff is already published. Swamp cannot end a nested observation
    // early, so leave its reviewer working and wait out the current one. The
    // user can act on the technical review meanwhile.
    if (published && beside?.waiting) {
      await dependencies.reportAgendaStatus(context, "waiting", "reconcile");
    }
    await stopBeside();
    await updateParallelReference();
  }
}

export function createDriveMethod(
  dependencies: IssueAgentDependencies = defaultDependencies,
  session = bootstrapSession,
) {
  return {
    kind: "action" as const,
    description:
      "Advance persisted pane work in the foreground until a human decision or blocker, without granting authorization",
    arguments: DriveInputSchema,
    execute: (
      input: z.infer<typeof DriveInputSchema>,
      context: IssueAgentContext,
    ) =>
      dependencies.withIssue(
        context,
        () =>
          drive(
            DriveInputSchema.parse(input),
            context,
            dependencies,
            session(context),
          ),
      ),
  };
}
