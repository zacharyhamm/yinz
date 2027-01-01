import { createHash } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";
import { z } from "npm:zod@4.6.7";
import {
  AdvisoryEvidence,
  FindingIdentity,
  GitBaseline,
  identityKey,
  PriorFindingOutcome,
  RepairMapping,
  RepairResponse,
  ReviewReplay,
  ReviewScope,
} from "./review_continuity.ts";
import { WorkerSelectionSchema } from "./worker_selection.ts";
import { evidenceDigest } from "./canonical.ts";

const Text = z.string().trim().min(1);
const Commit = z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/);
export const UserRequestSchema = z.string().min(1).refine(
  (request) => !!request.trim(),
  "Too small: request must not be blank",
);
const Workspace = z.string().regex(/^[a-z0-9][a-z0-9_-]{0,63}$/);

export const IssueSchema = z.object({
  workspace: Workspace,
  itemId: z.number().int().positive().safe(),
  text: z.string().min(1),
  note: z.string(),
  digest: z.string().regex(/^[0-9a-f]{64}$/),
}).strict();
export type Issue = z.infer<typeof IssueSchema>;

export const FindingSchema = z.object({
  id: Text,
  severity: z.enum(["low", "medium", "high", "critical"]),
  description: Text,
  resolution: Text.optional(),
  requirement: Text.optional(),
  mechanism: Text.optional(),
  evidence: z.array(Text).optional(),
  affectedPaths: z.array(Text).optional(),
  checkIds: z.array(Text).optional(),
  origin: FindingIdentity.optional(),
  crossRoleLinks: z.array(FindingIdentity).optional(),
  reopening: z.object({ rationale: Text, evidence: z.array(Text).min(1) })
    .strict().optional(),
}).strict();
const Severities = FindingSchema.shape.severity.options;
/**
 * Implementation review findings at these severities are recorded as follow-ups
 * instead of starting a repair round. Higher severities need a user decision.
 */
export const FOLLOW_UP_SEVERITIES: readonly z.infer<
  typeof FindingSchema
>["severity"][] = ["low"];
export function isFollowUpSeverity(
  severity: z.infer<typeof FindingSchema>["severity"],
) {
  return FOLLOW_UP_SEVERITIES.includes(severity);
}
function findings<T extends z.ZodType<{ id: string }>>(finding: T) {
  return z.array(finding).refine(
    (items) => new Set(items.map((item) => item.id)).size === items.length,
    "Finding IDs must be unique",
  );
}
export const FindingsSchema = findings(FindingSchema);
// Implementation reviews can compare a repair with its parent and the original
// issue or working behavior. Plan findings keep their existing contract.
const ImplementationFinding = FindingSchema.extend({
  comparison: z.object({
    path: Text,
    before: Text,
    after: Text,
    issueQuote: Text.optional(),
    original: Text.optional(),
  }).strict().optional(),
});
export const RevisionSchema = z.object({
  summary: Text,
  responses: z.array(
    z.object({
      findingId: Text,
      status: z.enum(["addressed", "disputed", "unresolved"]),
      rationale: Text,
      evidence: z.array(Text).min(1),
    }).strict(),
  ).refine(
    (responses) =>
      new Set(responses.map((r) => r.findingId)).size === responses.length,
    "Respond to each finding only once",
  ),
  acceptedDecisions: z.array(Text),
}).strict();
const CheckId = z.string().regex(
  /^[a-z0-9][a-z0-9_-]{0,47}$/,
  "Check IDs use lowercase letters, digits, '-' and '_' (at most 48 characters)",
);
const Argument = z.string().refine(
  (value) => !value.includes("\0"),
  "Command arguments cannot contain NUL",
);
const CheckCommand = z.array(Argument).min(1).refine(
  (argv) => (argv[0] ?? "x").trim().length > 0,
  "The command's executable must be nonempty",
);
/** One deterministic development check. The lifecycle runs argv verbatim, without a shell. */
export const CheckSchema = z.object({
  id: CheckId,
  command: CheckCommand,
  covers: z.array(Text).min(1),
}).strict();
export type Check = z.infer<typeof CheckSchema>;
/** A static check from the control checkout's configuration, run before plan checks. */
export const BaselineCheckSchema = z.object({
  id: CheckId,
  command: CheckCommand,
}).strict();
const Step = z.object({ id: Text, description: Text }).strict();
function planSteps<T extends z.ZodType<{ id: string }>>(step: T) {
  return z.array(step).min(1).refine(
    (steps) => new Set(steps.map((step) => step.id)).size === steps.length,
    "Plan step IDs must be unique",
  );
}
/** A draft describes the outcome, constraints and steps. Verification comes at review. */
export const DraftSchema = z.object({
  summary: Text,
  constraints: z.array(Text),
  steps: planSteps(Step),
}).strict();
const DetailedStep = Step.extend({ files: z.array(Text) });
const PlanBaseSchema = z.object({
  summary: Text,
  steps: planSteps(DetailedStep),
  testingStrategy: Text,
  assumptions: z.array(Text).optional(),
  revision: RevisionSchema.optional(),
  // Optional only for plans recorded before structured checks existed. Never
  // empty: isLegacyPlan treats any array as verifiable.
  checks: z.array(CheckSchema).min(1).optional(),
}).strict();
const CheckedPlanSchema = PlanBaseSchema.extend({
  checks: z.array(CheckSchema).min(1),
});
function validateChecks(
  plan: { steps: { id: string }[]; checks: Check[] },
  context: z.RefinementCtx,
) {
  const ids = new Set(plan.checks.map((check) => check.id));
  if (ids.size !== plan.checks.length) {
    context.addIssue({
      code: "custom",
      path: ["checks"],
      message: "Check IDs must be unique",
    });
  }
  const steps = new Set(plan.steps.map((step) => step.id));
  for (const [index, check] of plan.checks.entries()) {
    const unknown = check.covers.filter((id) => !steps.has(id));
    if (unknown.length) {
      context.addIssue({
        code: "custom",
        path: ["checks", index, "covers"],
        message: `Check ${check.id} covers unknown plan steps: ${
          unknown.join(", ")
        }`,
      });
    }
  }
}
/** Saved planning assignments and adoption records use the original detailed format. */
export const DetailedPlanSchema = CheckedPlanSchema.superRefine(validateChecks);
export const RevisionPlanSchema = CheckedPlanSchema.extend({
  revision: RevisionSchema,
}).superRefine(validateChecks);
const PlanContentSchema = PlanBaseSchema.extend({
  constraints: DraftSchema.shape.constraints.optional(),
  steps: planSteps(DetailedStep.partial({ files: true })),
  testingStrategy: Text.optional(),
});
export const PlanSchema = PlanContentSchema.extend({
  version: z.number().int().positive(),
}).refine(
  (plan) =>
    plan.constraints
      ? !plan.testingStrategy && !plan.assumptions && !plan.revision &&
        plan.steps.every((s) => !s.files)
      : !!plan.testingStrategy && plan.steps.every((s) => !!s.files),
  "Expected a brief plan with constraints or a complete legacy plan",
);
export type Plan = z.infer<typeof PlanSchema>;

/** Plans recorded before structured checks keep the reviewer-reported gate. */
export function isLegacyPlan(plan: Plan): boolean {
  return !plan.checks && !plan.constraints;
}
export const PlanReviewSchema = z.object({
  planVersion: z.number().int().positive(),
  findings: FindingsSchema,
}).strict();
// The shared action accepts both review formats. The draft selects the strict
// contract in transition(), after the assigned plan version is known.
export const ReviewWithRevisionSchema = PlanReviewSchema.extend({
  revisedPlan: DraftSchema,
  checks: z.array(CheckSchema).min(1),
});
export const CorrectnessReviewSchema = ReviewWithRevisionSchema.extend({
  findings: findings(
    FindingSchema.omit({ resolution: true }).extend({
      severity: z.enum(["medium", "high", "critical"]),
      requirement: Text,
      mechanism: Text,
      evidence: z.array(Text).min(1),
    }),
  ),
});
const CheckedReviewSchema = CorrectnessReviewSchema.superRefine(
  ({ revisedPlan, checks }, context) =>
    validateChecks({ ...revisedPlan, checks }, context),
);
const DispositionSchema = z.object({
  findingId: Text,
  disposition: z.enum(["resolved", "rejected", "downgraded"]),
  rationale: Text,
  evidence: z.array(Text).min(1),
  severity: FindingSchema.shape.severity.optional(),
}).strict().refine(
  (d) => d.disposition === "downgraded" ? !!d.severity : !d.severity,
  "Only downgrades require a corrected severity",
);
export const AdjudicationSchema = z.object({
  planVersion: z.number().int().positive(),
  reviewFingerprint: z.string().regex(/^[0-9a-f]{64}$/),
  dispositions: z.array(DispositionSchema).min(1).refine(
    (ds) => new Set(ds.map((d) => d.findingId)).size === ds.length,
    "Disposition IDs must be unique",
  ),
}).strict();
const PlanningContextSchema = z.object({
  generation: z.number().int().nonnegative(),
  initialPlanVersion: z.number().int().nonnegative(),
  automaticRevisionConsumed: z.boolean(),
  userFeedback: z.array(
    z.object({
      request: z.string().min(1),
      planVersion: z.number().int().nonnegative(),
    }).strict(),
  ),
  history: z.array(
    z.object({
      generation: z.number().int().nonnegative(),
      plan: PlanSchema,
      review: PlanReviewSchema.optional(),
      reviewFingerprint: z.string().optional(),
      adjudications: z.array(AdjudicationSchema),
    }).strict(),
  ),
  adjudications: z.array(AdjudicationSchema),
  acceptedDecisions: z.array(Text),
}).strict();
const PlanFindingIdsSchema = z.array(Text).min(1).refine(
  (ids) => new Set(ids).size === ids.length,
  "Deferred plan finding IDs must be unique",
);
/**
 * The user's explicit decision that the plan is sufficient despite these
 * unresolved findings, bound to the exact handoff and plan review it answered.
 */
const PlanDeferralInputSchema = z.object({
  handoffId: z.uuid(),
  reviewFingerprint: z.string().regex(/^[0-9a-f]{64}$/),
  findingIds: PlanFindingIdsSchema,
}).strict();
const ApprovalInputSchema = z.object({
  planVersion: z.number().int().positive(),
  request: UserRequestSchema,
  focusedChecks: z.literal(true).optional(),
  deferFindings: PlanDeferralInputSchema.optional(),
}).strict();
const ApprovalSchema = ApprovalInputSchema.omit({ deferFindings: true }).extend(
  {
    // The deferred findings as they stood at approval. They remain unresolved:
    // implementation reviewers revisit them against the committed change.
    deferredFindings: z.object({
      handoffId: z.uuid(),
      reviewFingerprint: z.string().regex(/^[0-9a-f]{64}$/),
      findings: FindingsSchema.refine((findings) => findings.length > 0),
    }).strict().optional(),
  },
).strict();
const ImplementationSchema = z.object({
  worktree: Text,
  branch: Text,
  head: Commit.optional(),
});
/** The lifecycle stages an adoption skips; reviews and verification never are. */
export const ADOPTION_SKIPS = ["plan", "review_plan", "implement"] as const;
/**
 * Work that was finished before its lifecycle began. Its plan version describes
 * the delivered change after the fact and was never reviewed; the user's request
 * authorized the skips and running the plan's checks.
 */
const AdoptionSchema = z.object({
  request: UserRequestSchema,
  worktree: Text,
  branch: Text,
  commit: Commit,
  planVersion: z.number().int().positive(),
  skipped: z.array(z.enum(ADOPTION_SKIPS)).min(1),
}).strict();
const CodeReviewSchema = z.object({
  planVersion: z.number().int().positive(),
  commit: Commit,
  steps: z.array(
    z.object({
      id: Text,
      status: z.enum(["implemented", "deviated"]),
      justification: Text.optional(),
    }).strict(),
  ),
  findings: findings(ImplementationFinding),
  priorFindings: z.array(PriorFindingOutcome).optional(),
  advisoryEvidence: z.array(AdvisoryEvidence).optional(),
  baseline: GitBaseline.optional(),
  // Stamped by the controller from the assignment; absent on earlier reviews.
  scope: ReviewScope.optional(),
  preliminaryChecks: z.array(
    z.object({
      command: Text,
      result: z.enum(["passed", "failed", "skipped"]),
      summary: Text,
    }).strict(),
  ).optional(),
}).strict();
/** UX review deliberately has no technical per-step conformance field. */
export const UxReviewSchema = CodeReviewSchema.pick({
  planVersion: true,
  commit: true,
  findings: true,
  preliminaryChecks: true,
  priorFindings: true,
  advisoryEvidence: true,
  baseline: true,
  scope: true,
}).extend({
  assessment: z.object({
    impact: z.enum(["material", "no_material_impact"]),
    summary: Text,
    assessedPaths: z.array(Text).min(1),
    limitations: z.array(Text),
  }).strict(),
}).strict();
const FindingRefSchema = z.object({
  role: z.enum(["review_code", "review_ux"]),
  findingId: Text,
}).strict();
const FindingRefsSchema = z.array(FindingRefSchema).refine(
  (refs) =>
    new Set(refs.map((ref) => JSON.stringify(ref))).size === refs.length,
  "Finding references must be unique",
);
const ReviewDecisionSchema = z.object({
  id: z.uuid(),
  reviewFingerprint: z.string().regex(/^[0-9a-f]{64}$/),
  request: UserRequestSchema,
  repair: FindingRefsSchema,
  ignore: FindingRefsSchema,
  // Recorded by drive under the user's standing auto-repair request.
  source: z.literal("auto_repair").optional(),
}).strict();
const RepairPlanSchema = CheckedPlanSchema.omit({ revision: true }).extend({
  findingMappings: z.array(RepairMapping).optional(),
  scopeChanges: z.array(Text).optional(),
  proposedTradeoffs: z.array(Text).optional(),
}).superRefine(
  validateChecks,
);
export const RepairResultSchema = z.object({
  summary: Text,
  commit: Commit,
  responses: z.array(RepairResponse).optional(),
  // Focused checks the repair adds; verification runs them after the plan's.
  checks: z.array(CheckSchema).min(1).refine(
    (checks) => new Set(checks.map((check) => check.id)).size === checks.length,
    "Check IDs must be unique",
  ).optional(),
  scopeChanges: z.array(Text).optional(),
  advisoryEvidence: z.array(AdvisoryEvidence).optional(),
}).strict();
const ReviewFixSchema = ReviewDecisionSchema.extend({
  planVersion: z.number().int().positive(),
  commit: Commit,
  // Preserve the source reviews across repairs and subsequent review rounds.
  codeReview: CodeReviewSchema,
  // Absent for decisions on code findings made before UX review runs.
  uxReview: UxReviewSchema.optional(),
  // Absent on decisions recorded before ignores carried across delta reviews.
  generation: Text.optional(),
  rollbackId: z.uuid().optional(),
  // Legacy: repair plans and their approval are no longer produced.
  plan: RepairPlanSchema.optional(),
  approval: UserRequestSchema.optional(),
  result: RepairResultSchema.optional(),
}).strict();
/** A low-severity finding deferred out of the repair loop. */
export const ReviewFollowUpSchema = z.object({
  finding: FindingIdentity,
  issueDigest: z.string().regex(/^[0-9a-f]{64}$/),
  commit: Commit,
  // The latest reported form; a raised severity makes it blocking again.
  detail: ImplementationFinding,
  // Separate Agenda item created at summarize; never the issue's own note.
  agendaItem: z.object({
    marker: Text,
    status: z.enum(["creating", "created"]),
    itemId: z.number().int().positive().safe().optional(),
  }).strict().refine(
    (item) => (item.status === "created") === (item.itemId !== undefined),
    "Only a created follow-up item has an ID",
  ).optional(),
}).strict();
export type ReviewFollowUp = z.infer<typeof ReviewFollowUpSchema>;
const RunFields = {
  // Null when the executable could not be started.
  exitCode: z.number().int().nullable(),
  durationMs: z.number().int().nonnegative(),
  // Exactly one of: the stored output, or why the check was not run.
  log: z.string().min(1).optional(),
  bootstrapLog: Text.optional(),
  skipped: Text.optional(),
  worktreeUnchanged: z.boolean(),
  // Set when the Git helper stopped the check at its time limit.
  timedOut: z.literal(true).optional(),
  status: z.enum(["passed", "failed"]),
};
type RunResult = {
  exitCode: number | null;
  log?: string;
  skipped?: string;
  timedOut?: true;
  worktreeUnchanged: boolean;
  status: "passed" | "failed";
};
function refineRun<T extends z.ZodType<RunResult>>(schema: T) {
  return schema.refine(
    (result) => (result.log === undefined) !== (result.skipped === undefined),
    "A check result has either a log or a skip reason",
  ).refine(
    (result) => !result.timedOut || result.exitCode === null,
    "A timed-out check has no exit code",
  ).refine(
    (result) => !result.skipped || result.status === "failed",
    "A skipped check cannot pass",
  );
}
const CheckResultSchema = refineRun(CheckSchema.extend(RunFields).strict());
export const BaselineResultSchema = refineRun(
  BaselineCheckSchema.extend(RunFields).strict(),
);
/**
 * Whether the reviewed commit would rebase onto local main without conflicts.
 * Unavailable is not a failure: the merge rebases again before its gate.
 */
export const RebaseProbeSchema = z.object({
  main: Commit.optional(),
  status: z.enum(["clean", "conflicts", "unavailable"]),
  paths: z.array(Text).optional(),
  pathsTruncated: z.number().int().positive().optional(),
  reason: Text.optional(),
}).strict().refine(
  (probe) => probe.status === "unavailable" || probe.main !== undefined,
  "A clean or conflicting rebase probe names the local main commit",
).refine(
  (probe) => (probe.status === "conflicts") === (probe.paths !== undefined),
  "Only a conflicting rebase probe lists paths",
).refine(
  (probe) => (probe.status === "unavailable") === (probe.reason !== undefined),
  "Only an unavailable rebase probe has a reason",
).refine(
  (probe) => probe.pathsTruncated === undefined || probe.status === "conflicts",
  "Only a conflicting rebase probe truncates paths",
);
export type RebaseProbe = z.infer<typeof RebaseProbeSchema>;
export const BootstrapPin = z.string().regex(/^[0-9a-f]{64}$/);
const ScopedVerification = z.object({
  pin: BootstrapPin,
  waiver: Text,
  omittedBaseline: z.array(Text),
}).strict();
/** One lifecycle-run verification of the plan's checks at an exact commit. */
export const VerificationSchema = z.object({
  id: z.uuid(),
  planVersion: z.number().int().positive(),
  commit: Commit,
  branch: Text,
  startedAt: z.iso.datetime(),
  finishedAt: z.iso.datetime(),
  status: z.enum(["passed", "failed"]),
  checks: z.array(CheckResultSchema).min(1),
  // Absent on verifications recorded before baseline checks and the probe.
  baseline: z.array(BaselineResultSchema).min(1).optional(),
  rebaseProbe: RebaseProbeSchema.optional(),
  bootstrap: ScopedVerification.optional(),
  focusedChecks: z.literal(true).optional(),
}).strict();
export type Verification = z.infer<typeof VerificationSchema>;
type RunRecord = Pick<
  RunResult,
  "exitCode" | "skipped" | "timedOut" | "worktreeUnchanged"
>;

/** Quote argv for display only; the lifecycle never runs it through a shell. */
export function displayCommand(argv: string[]) {
  return argv.map((value) =>
    /^[A-Za-z0-9_@%+=:,./-]+$/.test(value)
      ? value
      : `'${value.replaceAll("'", `'"'"'`)}'`
  ).join(" ");
}

/** How one check ended, shared by the checklist and drive's blocked reason. */
export function checkOutcome(check: RunRecord) {
  if (check.skipped) return "not run";
  const ended = check.timedOut
    ? "timed out"
    : `exit ${check.exitCode ?? "(could not start)"}`;
  return check.worktreeUnchanged
    ? ended
    : `${ended}; changed the worktree, branch or HEAD`;
}

/**
 * The deterministic evidence a merge of the reviewed commit requires. `ready`,
 * `drive` and the handoff summary all read this, so they cannot disagree.
 */
export type MergeGate =
  | { kind: "legacy"; failedPreliminary: boolean }
  | { kind: "unverified" }
  | { kind: "failed"; verification: Verification }
  | { kind: "passed"; verification: Verification };

export function mergeGate(
  plan: Plan,
  review: Pick<
    z.infer<typeof CodeReviewSchema>,
    "commit" | "preliminaryChecks"
  >,
  verification: Verification | undefined,
  uxReview?: Pick<z.infer<typeof UxReviewSchema>, "preliminaryChecks">,
): MergeGate {
  if (isLegacyPlan(plan)) {
    return {
      kind: "legacy",
      failedPreliminary: [review, uxReview].some((r) =>
        r?.preliminaryChecks?.some((check) => check.result === "failed")
      ),
    };
  }
  if (
    !verification || verification.commit !== review.commit ||
    verification.planVersion !== plan.version
  ) {
    return { kind: "unverified" };
  }
  return { kind: verification.status, verification };
}

export function failedCheckIds(verification: Verification): string[] {
  return [
    ...(verification.rebaseProbe?.status === "conflicts"
      ? ["rebase-probe"]
      : []),
    ...(verification.baseline ?? [])
      .filter((check) => check.status === "failed")
      .map((check) => `baseline:${check.id}`),
    ...verification.checks
      .filter((check) => check.status === "failed")
      .map((check) => check.id),
  ];
}

const PROBE_PATHS_SHOWN = 20;

/** The rebase probe's conflicting paths, capped for display. */
export function probeConflictPaths(probe: RebaseProbe): string {
  const paths = probe.paths ?? [];
  const more = paths.length - PROBE_PATHS_SHOWN + (probe.pathsTruncated ?? 0);
  return paths.slice(0, PROBE_PATHS_SHOWN).join(", ") +
    (more > 0 ? ` (+${more} more)` : "");
}

/**
 * One item per failure: probe conflicts, then failed baseline checks, then
 * failed plan checks. `logRef` turns a stored log name into what the reader
 * should run; the default keeps the resource name.
 */
export function verificationFailureItems(
  verification: Verification,
  logRef?: (log: string) => string,
): string[] {
  const item = (
    label: string,
    check: RunRecord & { log?: string; bootstrapLog?: string },
  ) =>
    `${label} (${
      check.skipped ??
        `${checkOutcome(check)}; log: ${
          logRef ? check.bootstrapLog ?? logRef(check.log!) : check.log!
        }`
    })`;
  const probe = verification.rebaseProbe;
  return [
    ...(probe?.status === "conflicts"
      ? [
        `rebase conflicts with local main ${probe.main} in ${
          probeConflictPaths(probe)
        }`,
      ]
      : []),
    ...(verification.baseline ?? [])
      .filter((check) => check.status === "failed")
      .map((check) => item(`baseline ${check.id}`, check)),
    ...verification.checks
      .filter((check) => check.status === "failed")
      .map((check) => item(check.id, check)),
  ];
}

export function describeVerificationFailure(
  verification: Verification,
  logRef?: (log: string) => string,
): string {
  return `Verification ${verification.id} failed at ${verification.commit} (plan version ${verification.planVersion}): ${
    verificationFailureItems(verification, logRef).join("; ")
  }`;
}
export const AttemptSchema = z.object({
  id: z.uuid(),
  originalHead: Commit,
  skipCiRequest: Text.optional(),
  bootstrapPin: BootstrapPin.optional(),
  focusedVerificationId: z.uuid().optional(),
  startedAt: z.iso.datetime(),
}).strict();
/** One failed merge attempt, kept as a fact across repair, rollback and later merges. */
export const MergeFailureSchema = z.object({
  attemptId: z.uuid(),
  at: z.iso.datetime(),
  originalCommit: Commit,
  rebasedCommit: Commit.optional(),
  summary: Text,
  failure: Text,
  ciStatus: Text,
  // The merge-gate log under the repository's lifecycle directory, when CI ran.
  log: Text.optional(),
  // The Swamp copy of the helper's output for the whole attempt.
  logResource: Text,
  exitCode: z.number().int().nullable().optional(),
  phases: z.array(
    z.object({ name: Text, status: z.enum(["passed", "failed"]) }).strict(),
  ),
  failedTests: z.array(Text),
  failedTestsTruncated: z.number().int().positive().optional(),
}).strict();
export type MergeFailure = z.infer<typeof MergeFailureSchema>;
export const PreviousAttemptSchema = z.object({
  attemptId: z.uuid(),
  summary: Text,
  log: Text.optional(),
}).strict();
export const FocusedGateFields = {
  mode: z.literal("focused"),
  request: UserRequestSchema,
  verificationId: z.uuid(),
  checks: z.array(CheckSchema).min(1),
  outcomes: z.array(
    z.object({
      exitCode: z.number().int().nullable(),
      log: Text,
      failure: Text.optional(),
    }).strict(),
  ),
};
export const PassedFocusedGateSchema = z.object({
  ...FocusedGateFields,
  status: z.literal("passed"),
}).strict().refine(
  (gate) =>
    gate.outcomes.length === gate.checks.length &&
    gate.outcomes.every((outcome) =>
      outcome.exitCode === 0 && !outcome.failure
    ),
  "A focused pass requires a successful logged outcome for every approved check",
);
export const ReceiptSchema = z.object({
  attemptId: z.uuid(),
  originalCommit: Commit,
  rebasedCommit: Commit,
  baseCommit: Commit,
  mergedCommit: Commit,
  worktree: Text,
  branch: Text,
  ciStatus: z.enum(["passed", "skipped"]),
  focusedGate: PassedFocusedGateSchema.optional(),
  skipCiRequest: Text.optional(),
  mergedAt: z.iso.datetime(),
  bootstrapPin: BootstrapPin.optional(),
  previousAttempts: z.array(PreviousAttemptSchema).optional(),
}).strict();
export const CloseoutFenceSchema = z.object({
  server_instance: Text,
  pane_id: z.string().regex(/^terminal_[0-9]+$/),
  provider: Text,
  conversation: Text,
  input_revision: z.number().int().nonnegative().safe(),
  turn: z.string(),
}).strict();
export const CloseoutOriginSchema = z.object({
  session: Text,
  paneId: z.string().regex(/^terminal_[0-9]+$/),
  server_instance: Text,
  provider: Text,
  conversation: Text,
}).strict();
const FileIdentitySchema = z.object({ device: Text, inode: Text }).strict();
export const CloseoutTargetSchema = z.object({
  worktree: Text,
  branch: Text,
  head: Commit,
  gitDir: Text,
  branchIdentity: Text,
  directoryIdentity: FileIdentitySchema,
  registrationIdentity: FileIdentitySchema,
  linkIdentity: FileIdentitySchema,
  gitLink: z.string().min(1),
  owner: z.object({ issueKey: Text, worktree: Text, branch: Text }).strict(),
}).strict();
export const CloseoutGitResultSchema = z.object({
  cleanupId: z.uuid(),
  target: CloseoutTargetSchema,
  worktree: z.enum(["pending", "removing", "removed"]),
  branch: z.enum(["pending", "deleting", "removed"]),
}).strip();
export const CloseoutSchema = z.object({
  id: z.uuid(),
  offerId: z.uuid(),
  issueDigest: Text,
  attemptId: z.uuid(),
  rollbackId: z.uuid().optional(),
  origin: CloseoutOriginSchema.optional(),
  paneRef: Text.optional(),
  target: z.union([
    CloseoutTargetSchema,
    CloseoutTargetSchema.pick({ worktree: true, branch: true, head: true }),
  ]),
  fence: CloseoutFenceSchema.optional(),
  decision: z.enum(["offered", "declined", "accepted", "invalidated"]),
  request: UserRequestSchema.optional(),
  authorizedRequest: UserRequestSchema.optional(),
  git: z.enum(["pending", "complete"]),
  gitResult: CloseoutGitResultSchema.optional(),
  pane: z.enum(["pending", "unknown", "closed", "absent", "expired"]),
  failure: z.object({ stage: z.enum(["git", "pane"]), message: Text }).strict()
    .optional(),
}).strict();
// A rebase between reviews gives UX its own source for later replays.
const ReviewReplayPair = ReviewReplay.extend({ ux: ReviewReplay.optional() });
export const StateSchema = z.object({
  issue: IssueSchema,
  // Absent only in legacy states, which retain implementation/control selection.
  workerWorktree: Text.optional(),
  workerAgent: WorkerSelectionSchema.optional(),
  closeout: CloseoutSchema.optional(),
  closeoutHistory: z.array(CloseoutSchema).optional(),
  phase: z.enum([
    "triaging",
    "classified",
    "planning",
    "approved",
    "implementing",
    "ready",
    "merged",
    "done",
  ]),
  planVersion: z.number().int().nonnegative(),
  planningContext: PlanningContextSchema.optional(),
  // Fences evidence from an earlier attempt even when rollback restores the same phase.
  rollbackId: z.uuid().optional(),
  classification: z.object({
    classification: z.enum(["bug", "feature", "maintenance", "security"]),
    summary: Text,
  }).optional(),
  plan: PlanSchema.optional(),
  planReview: PlanReviewSchema.optional(),
  approval: ApprovalSchema.optional(),
  implementation: ImplementationSchema.optional(),
  adoption: AdoptionSchema.optional(),
  codeReview: CodeReviewSchema.optional(),
  uxReview: UxReviewSchema.optional(),
  reviewDecisions: z.array(ReviewFixSchema).optional(),
  automaticRepairRounds: z.number().int().nonnegative().optional(),
  // Bind a repair to its source reviews and accepted implementation receipt.
  // An operator reason alone permits only an exact replay of the old work.
  repairReviewBase: z.object({
    replayOnly: z.boolean(),
    review_code: z.string().regex(/^[0-9a-f]{64}$/),
    review_ux: z.string().regex(/^[0-9a-f]{64}$/),
    reviewReplay: ReviewReplayPair.optional(),
    result: Commit.optional(),
  }).strict().optional(),
  // The accepted reviews retain the commits the workers actually inspected.
  reviewReplay: ReviewReplayPair.optional(),
  reviewFollowUps: z.array(ReviewFollowUpSchema).optional(),
  reviewHistory: z.array(
    z.object({
      issueDigest: Text,
      generation: Text,
      rollbackId: z.uuid().optional(),
      role: z.enum(["review_code", "review_ux"]),
      fingerprint: Text,
      reason: Text,
      review: z.union([CodeReviewSchema, UxReviewSchema]),
    }).strict(),
  ).optional(),
  verification: VerificationSchema.optional(),
  mergeAuthorization: z.object({
    commit: Commit,
    planVersion: z.number().int().positive(),
    request: UserRequestSchema,
  }).optional(),
  attempt: AttemptSchema.optional(),
  receipt: ReceiptSchema.optional(),
  mergeFailures: z.array(MergeFailureSchema).optional(),
  outcome: z.object({ outcomeMet: z.literal(true), summary: Text }).optional(),
  // Set by an explicit rollback of a landed merge's outcome: drive then waits
  // for a corrected summarize instead of recording the outcome automatically.
  outcomeRollback: z.literal(true).optional(),
  lastFailure: Text.optional(),
  /**
   * Review fingerprints that compaction preserved: the digest of a review
   * fingerprint's input after its diff bodies moved out of line, mapped to the
   * fingerprint the same input had with the bodies inline. Findings, decisions
   * and handoffs recorded before compaction keep their identities.
   */
  fingerprintAliases: z.record(
    z.string().regex(/^[0-9a-f]{64}$/),
    z.string().regex(/^[0-9a-f]{64}$/),
  ).optional(),
});
export type LifecycleState = z.infer<typeof StateSchema>;

function sha256Json(value: unknown): string {
  return createHash("sha256").update(JSON.stringify(value)).digest("hex");
}
/** A fingerprint input's digest, or the fingerprint compaction recorded for it. */
export function aliasedFingerprint(
  state: LifecycleState,
  digest: string,
): string {
  const aliases = state.fingerprintAliases;
  return aliases && Object.hasOwn(aliases, digest) ? aliases[digest] : digest;
}

/** The digest of an implementation review fingerprint's input, never aliased. */
export function implementationReviewDigest(
  state: LifecycleState,
  role: "review_code" | "review_ux",
  review = role === "review_code" ? state.codeReview : state.uxReview,
) {
  return sha256Json({ issue: state.issue.digest, role, review });
}
/** Role fingerprints disambiguate findings without conflating the two reviews. */
export function implementationReviewFingerprint(
  state: LifecycleState,
  role: "review_code" | "review_ux",
  review = role === "review_code" ? state.codeReview : state.uxReview,
) {
  return aliasedFingerprint(
    state,
    implementationReviewDigest(state, role, review),
  );
}

/** Canonical digest of a whole lifecycle state; fences tasks and handoffs. */
export function stateDigest(state: LifecycleState): string {
  return evidenceDigest(state);
}
/** The few lifecycle fields readers of a handoff need without its state. */
export const LifecycleSummarySchema = z.object({
  issue: z.object({
    workspace: Workspace,
    itemId: z.number().int().positive().safe(),
    text: z.string().min(1),
    digest: z.string().regex(/^[0-9a-f]{64}$/),
  }).strict(),
  phase: StateSchema.shape.phase,
  planVersion: z.number().int().nonnegative(),
  rollbackId: z.uuid().optional(),
  mergeAuthorization: z.object({
    commit: Commit,
    planVersion: z.number().int().positive(),
  }).strict().optional(),
  attemptId: z.uuid().optional(),
}).strict();
export function lifecycleSummary(
  state: LifecycleState,
): z.infer<typeof LifecycleSummarySchema> {
  return LifecycleSummarySchema.parse({
    issue: {
      workspace: state.issue.workspace,
      itemId: state.issue.itemId,
      text: state.issue.text,
      digest: state.issue.digest,
    },
    phase: state.phase,
    planVersion: state.planVersion,
    ...(state.rollbackId ? { rollbackId: state.rollbackId } : {}),
    ...(state.mergeAuthorization
      ? {
        mergeAuthorization: {
          commit: state.mergeAuthorization.commit,
          planVersion: state.mergeAuthorization.planVersion,
        },
      }
      : {}),
    ...(state.attempt ? { attemptId: state.attempt.id } : {}),
  });
}
export function archiveReviews(
  state: LifecycleState,
  reason: string,
  only?: "review_code" | "review_ux",
) {
  for (const role of ["review_code", "review_ux"] as const) {
    if (only && role !== only) continue;
    const review = role === "review_code" ? state.codeReview : state.uxReview;
    if (!review) continue;
    const fingerprint = implementationReviewFingerprint(state, role, review);
    if (
      state.reviewHistory?.some((h) =>
        h.fingerprint === fingerprint && h.role === role
      )
    ) continue;
    (state.reviewHistory ??= []).push({
      issueDigest: state.issue.digest,
      generation: planningGeneration(state),
      rollbackId: state.rollbackId,
      role,
      fingerprint,
      reason,
      review: structuredClone(review),
    });
  }
}

/** Omission never closes an obligation. Legacy history is used only where present. */
export function priorImplementationFindings(state: LifecycleState) {
  const history = [...(state.reviewHistory ?? [])];
  for (const role of ["review_code", "review_ux"] as const) {
    const review = role === "review_code" ? state.codeReview : state.uxReview;
    if (review) {
      const fingerprint = implementationReviewFingerprint(state, role, review);
      // A gate repair can restore the exact pair archived on failure.
      if (
        state.reviewReplay &&
        history.some((h) => h.role === role && h.fingerprint === fingerprint)
      ) continue;
      history.push({
        issueDigest: state.issue.digest,
        generation: planningGeneration(state),
        rollbackId: state.rollbackId,
        role,
        review,
        fingerprint,
        reason: "current review",
      });
    }
  }
  const records = new Map<string, {
    ref: z.infer<typeof FindingIdentity>;
    finding: z.infer<typeof ImplementationFinding>;
    fixed: boolean;
    sourceReview: string;
    evidence: string[];
  }>();
  for (const entry of history) {
    // Changed requirements retain archives as context but establish new obligations.
    if (entry.issueDigest !== state.issue.digest) continue;
    for (const outcome of entry.review.priorFindings ?? []) {
      const prior = records.get(identityKey(outcome.finding));
      if (prior) {
        prior.fixed = outcome.outcome === "verified_fixed";
        prior.evidence.push(...outcome.evidence);
      }
    }
    for (const finding of entry.review.findings) {
      const earlier = [...records.values()].find((r) =>
        r.ref.role === entry.role && r.finding.id === finding.id
      );
      const ref = finding.origin ?? earlier?.ref ?? {
        issue: `${state.issue.workspace}/${state.issue.itemId}`,
        role: entry.role,
        reviewFingerprint: entry.fingerprint,
        findingId: finding.id,
      };
      records.set(identityKey(ref), {
        ref,
        finding,
        fixed: !!finding.resolution,
        sourceReview: entry.fingerprint,
        evidence: [
          ...(earlier?.evidence ?? []),
          ...(finding.evidence ?? []),
          ...(finding.reopening?.evidence ?? []),
        ],
      });
    }
  }
  return [...records.values()];
}
export function selectedRepairFindings(state: LifecycleState) {
  const fix = activeReviewFix(state);
  if (!fix) return [];
  const prior = priorImplementationFindings(state);
  return fix.repair.map((selected) => {
    const record = prior.find((p) =>
      p.ref.role === selected.role && p.finding.id === selected.findingId
    );
    if (!record) {
      throw new Error("Selected repair has no authoritative source finding");
    }
    return record;
  });
}
function completeReferences(
  expected: z.infer<typeof FindingIdentity>[],
  actual: z.infer<typeof FindingIdentity>[],
  label: string,
) {
  const keys = actual.map(identityKey);
  if (
    new Set(keys).size !== keys.length || expected.length !== actual.length ||
    expected.some((ref) => !keys.includes(identityKey(ref)))
  ) {
    throw new Error(
      `${label} must cover every selected/prior finding exactly once; unknown or duplicate references are rejected`,
    );
  }
}
export function validateRepairMappings(
  state: LifecycleState,
  plan: z.infer<typeof RepairPlanSchema>,
  required: boolean,
) {
  if (!required && !plan.findingMappings) return;
  const mappings = plan.findingMappings ?? [];
  completeReferences(
    selectedRepairFindings(state).map((p) => p.ref),
    mappings.map((m) => m.finding),
    "Repair mappings",
  );
  for (const mapping of mappings) {
    if (
      new Set(mapping.steps).size !== mapping.steps.length ||
      new Set(mapping.checks).size !== mapping.checks.length ||
      mapping.steps.some((id) => !plan.steps.some((s) => s.id === id)) ||
      mapping.checks.some((id) => !plan.checks.some((c) => c.id === id)) ||
      mapping.steps.some((id) =>
        !plan.checks.some((c) =>
          mapping.checks.includes(c.id) && c.covers.includes(id)
        )
      )
    ) {
      throw new Error(
        "Repair mapping needs known steps and checks covering those steps",
      );
    }
  }
}
export function validateRepairResponses(
  state: LifecycleState,
  result: z.infer<typeof RepairResultSchema>,
  required: boolean,
) {
  if (!required && !result.responses) return;
  completeReferences(
    selectedRepairFindings(state).map((p) => p.ref),
    (result.responses ?? []).map((r) => r.finding),
    "Repair responses",
  );
  const ids = new Set(
    [
      ...(state.plan?.checks ?? []),
      ...approvedLegacyRepairChecks(activeReviewFix(state)),
      ...(result.checks ?? []),
    ].map((c) => c.id),
  );
  for (const response of result.responses ?? []) {
    if (response.checkIds.some((id) => !ids.has(id))) {
      throw new Error("Repair response cites an unknown approved check");
    }
  }
}
/** A legacy repair plan's checks count only when the user approved that plan. */
function approvedLegacyRepairChecks(
  fix: z.infer<typeof ReviewFixSchema> | undefined,
) {
  return fix?.plan && fix.approval ? fix.plan.checks : [];
}
/** Scope and check rules for a repair result, whatever its contract version. */
export function validateRepairResult(
  state: LifecycleState,
  result: z.infer<typeof RepairResultSchema>,
) {
  if (result.scopeChanges?.length) {
    throw new Error(
      "Repairs cover only the selected findings: report a finding that needs broader work as unresolved; broader scope needs a plan revision",
    );
  }
  const planIds = new Set((state.plan?.checks ?? []).map((c) => c.id));
  const clash = (result.checks ?? []).find((c) => planIds.has(c.id));
  if (clash) {
    throw new Error(
      `Repair check ${clash.id} reuses an approved plan check ID; choose a new ID`,
    );
  }
}
/** Prior findings of one review role that a new review must account for. */
export function priorFindingObligations(
  state: LifecycleState,
  role: "review_code" | "review_ux",
) {
  const deferred = new Set(
    activeFollowUps(state).map((f) => identityKey(f.finding)),
  );
  return priorImplementationFindings(state).filter((p) =>
    p.ref.role === role && !p.fixed && !deferred.has(identityKey(p.ref))
  );
}
// Reviewers often cite "./path" or "path:line".
export const repositoryPath = (path: string) =>
  path.trim().replace(/^\.\//, "").replace(/:\d+(?:[-:]\d+)?$/, "");
// A shared file is not itself evidence of a regression. Bind the comparison
// to the repair, and the affected behavior to the issue or pre-feature users.
function validateRegression(
  issue: Issue,
  finding: z.infer<typeof ImplementationFinding>,
  paths: Set<string>,
) {
  const c = finding.comparison;
  if (
    !c || !paths.has(c.path) ||
    !finding.affectedPaths?.some((path) => repositoryPath(path) === c.path) ||
    !finding.mechanism || !finding.evidence?.length || c.before === c.after
  ) {
    throw new Error(
      `Delta regression ${finding.id} needs comparison.path in the repair diff and affectedPaths, distinct before/after behavior for the same trigger, a mechanism and source evidence`,
    );
  }
  if (
    c.issueQuote
      ? !issue.text.includes(c.issueQuote) && !issue.note.includes(c.issueQuote)
      : !c.original || c.original === c.after
  ) {
    throw new Error(
      `Delta regression ${finding.id} needs a verbatim comparison.issueQuote from the issue title or note, or comparison.original showing working behavior at the feature merge base`,
    );
  }
}
export function validateImplementationReview(
  state: LifecycleState,
  role: "review_code" | "review_ux",
  review: z.infer<typeof CodeReviewSchema> | z.infer<typeof UxReviewSchema>,
  required: boolean,
  { bounded = false }: { bounded?: boolean } = {},
) {
  const allPrior = priorImplementationFindings(state);
  const prior = allPrior.filter((p) => p.ref.role === role);
  const outcomes = review.priorFindings ?? [];
  if (required || review.priorFindings) {
    const obligations = priorFindingObligations(state, role);
    const extras = outcomes.filter((o) =>
      !obligations.some((p) => identityKey(p.ref) === identityKey(o.finding))
    );
    if (
      extras.some((o) =>
        !prior.some((p) => identityKey(p.ref) === identityKey(o.finding))
      )
    ) {
      throw new Error("Unknown prior review finding reference");
    }
    completeReferences(
      [
        ...obligations.map((p) => p.ref),
        ...extras.map((o) => o.finding),
      ],
      outcomes.map((o) => o.finding),
      "Review outcomes",
    );
  }
  const checks = new Set(
    [
      ...(state.plan?.checks ?? []),
      ...(state.reviewDecisions ?? []).flatMap((d) => [
        ...(d.plan?.checks ?? []),
        ...(d.result?.checks ?? []),
      ]),
    ].map((c) => c.id),
  );
  const scope = review.scope;
  if (scope?.kind === "delta") {
    const paths = new Set(scope.paths);
    const obligations = new Set(scope.findings.map(identityKey));
    for (const finding of review.findings) {
      // Only the actual outstanding obligations may persist without a new
      // comparison. An old origin alone cannot reopen a closed/deferred issue.
      if (
        bounded && !finding.resolution &&
        (!finding.origin || finding.reopening ||
          !obligations.has(identityKey(finding.origin)))
      ) {
        validateRegression(state.issue, finding, paths);
      }
      if (
        !finding.origin &&
        !finding.affectedPaths?.some((path) => paths.has(repositoryPath(path)))
      ) {
        throw new Error(
          `Delta re-review reports only regressions in the repair diff: ${finding.id} names no path the repair changed (${
            scope.paths.join(", ")
          })`,
        );
      }
    }
  }
  for (const finding of review.findings) {
    if (
      required && (!finding.affectedPaths?.length || !finding.evidence?.length)
    ) {
      throw new Error(
        "Review findings need affected paths and source/behavior evidence",
      );
    }
    if (
      finding.crossRoleLinks?.some((ref) =>
        ref.role === role ||
        !allPrior.some((p) => identityKey(p.ref) === identityKey(ref))
      ) ||
      new Set((finding.crossRoleLinks ?? []).map(identityKey)).size !==
        (finding.crossRoleLinks ?? []).length
    ) {
      throw new Error(
        "Cross-role links must cite distinct known findings from the independent other role",
      );
    }
    if (finding.checkIds?.some((id) => !checks.has(id))) {
      throw new Error("Finding cites an unknown approved check");
    }
    const old = prior.find((p) => p.finding.id === finding.id);
    if (
      finding.origin &&
      (!old || identityKey(finding.origin) !== identityKey(old.ref))
    ) throw new Error("Unknown finding lineage");
    if (
      required && old &&
      (!finding.origin || identityKey(finding.origin) !== identityKey(old.ref))
    ) throw new Error("Persistent findings must retain their origin identity");
    if (old?.fixed && !finding.resolution) {
      if (
        !finding.reopening ||
        !finding.reopening.evidence.some((e) => !old.evidence.includes(e))
      ) {
        throw new Error(
          `Reopening ${finding.id} requires new evidence and a rationale addressing its prior disposition`,
        );
      }
      if (
        !outcomes.some((o) =>
          identityKey(o.finding) === identityKey(old.ref) &&
          o.outcome === "reopened"
        )
      ) throw new Error("Reopened finding needs an explicit review outcome");
    }
  }
  for (const outcome of outcomes) {
    const finding = review.findings.find((f) =>
      f.id === outcome.finding.findingId
    );
    if (outcome.outcome === "persists" && (!finding || finding.resolution)) {
      throw new Error("Persisting finding must remain visibly unresolved");
    }
    if (
      outcome.outcome === "verified_fixed" && finding && !finding.resolution
    ) {
      throw new Error("Verified fixed outcome contradicts unresolved finding");
    }
    if (
      outcome.outcome === "reopened" &&
      (!finding || finding.resolution || !finding.reopening ||
        !finding.reopening.evidence.some((e) => outcome.evidence.includes(e)))
    ) {
      throw new Error(
        "Reopening needs a visible finding, rationale and concrete new evidence",
      );
    }
  }
}

/** Lazily upgrade live state only; saved snapshots and prompts remain untouched. */
export function planningContext(state: LifecycleState) {
  return state.planningContext ??= {
    generation: 0,
    initialPlanVersion: 0,
    automaticRevisionConsumed: state.planVersion > 1,
    userFeedback: [],
    history: [],
    adjudications: [],
    acceptedDecisions: [],
  };
}
/** Record a user's planning instruction once per plan version. */
export function recordFeedback(
  state: LifecycleState,
  request: string,
  planVersion: number,
): void {
  const { userFeedback } = planningContext(state);
  if (
    !userFeedback.some((feedback) =>
      feedback.request === request && feedback.planVersion === planVersion
    )
  ) userFeedback.push({ request, planVersion });
}
export function planningGeneration(state: LifecycleState): string {
  return `${state.issue.digest}:${state.planningContext?.generation ?? 0}`;
}
export function initialPlanning(state: LifecycleState): boolean {
  return state.planVersion === (state.planningContext?.initialPlanVersion ?? 0);
}
/** An explicit rollback to a brief plan starts a fresh draft, even with prior versions. */
export function legacyRevision(state: LifecycleState): boolean {
  return !initialPlanning(state) &&
    !(state.plan ?? state.planningContext?.history.at(-1)?.plan)?.constraints;
}
export function archivePlanning(state: LifecycleState): void {
  const context = planningContext(state);
  if (!state.plan) return;
  const entry = {
    generation: context.generation,
    plan: state.plan,
    ...(state.planReview
      ? {
        review: state.planReview,
        reviewFingerprint: reviewFingerprint(state),
      }
      : {}),
    adjudications: context.adjudications.filter((a) =>
      a.planVersion === state.plan!.version
    ),
  };
  const samePlan = (old: (typeof context.history)[number]) =>
    old.generation === entry.generation &&
    JSON.stringify(old.plan) === JSON.stringify(entry.plan);
  if (!entry.review && context.history.some(samePlan)) return;
  // Keep one entry per plan and review: a reviewed entry supersedes its
  // unreviewed one, and later adjudications extend it instead of duplicating it.
  const index = context.history.findIndex((old) =>
    samePlan(old) &&
    (!old.review || JSON.stringify(old.review) === JSON.stringify(entry.review))
  );
  if (index >= 0) context.history[index] = structuredClone(entry);
  else context.history.push(structuredClone(entry));
}
export function reviewFingerprint(state: LifecycleState): string {
  return createHash("sha256").update(JSON.stringify({
    generation: planningGeneration(state),
    plan: state.plan,
    review: state.planReview,
  })).digest("hex");
}
function applyDispositions(
  findings: z.infer<typeof FindingsSchema>,
  adjudications: z.infer<typeof AdjudicationSchema>[],
  fingerprint?: string,
) {
  const dispositions = adjudications.filter((a) =>
    a.reviewFingerprint === fingerprint
  ).flatMap((a) => a.dispositions);
  // Dispositions accumulate: a later downgrade never erases an earlier resolution.
  return findings.map((finding) =>
    dispositions.filter((d) => d.findingId === finding.id).reduce(
      (current, d) =>
        d.disposition === "downgraded"
          ? { ...current, severity: d.severity! }
          : { ...current, resolution: d.rationale },
      finding,
    )
  );
}
export function effectivePlanFindings(state: LifecycleState) {
  return applyDispositions(
    state.planReview?.findings ?? [],
    state.planningContext?.adjudications ?? [],
    reviewFingerprint(state),
  );
}
/** Latest review in this generation, including after a planning rollback. */
export function previousPlanFindings(state: LifecycleState) {
  if (state.planReview) return effectivePlanFindings(state);
  const prior = state.planningContext?.history.findLast((h) =>
    h.generation === state.planningContext?.generation && h.review
  );
  return prior
    ? applyDispositions(
      prior.review!.findings,
      prior.adjudications,
      prior.reviewFingerprint,
    )
    : [];
}
/** Applied to new evidence only. Historical submissions retain their contract. */
export function validateFindingEvidence(
  findings: z.infer<typeof FindingsSchema>,
  delta = false,
) {
  for (const f of findings) {
    if (delta && !f.origin && (!f.mechanism || !f.evidence?.length)) {
      throw new Error(
        `Delta regression ${f.id} needs the before/after failure mechanism and comparison evidence`,
      );
    }
    if (f.severity === "medium" && (!f.mechanism || !f.evidence?.length)) {
      throw new Error(
        `Medium defect ${f.id} needs a trigger in mechanism, consequence in description and supporting evidence. Record optional improvements as low.`,
      );
    }
  }
}
export function validatePlanReview(
  state: LifecycleState,
  review: z.infer<typeof PlanReviewSchema>,
) {
  const generation = state.planningContext?.generation ?? 0;
  const history = [
    ...(state.planningContext?.history ?? []).filter((h) =>
      h.generation === generation
    ),
    ...(state.planReview
      ? [{
        review: state.planReview,
        reviewFingerprint: reviewFingerprint(state),
        adjudications: state.planningContext?.adjudications ?? [],
      }]
      : []),
  ];
  for (const finding of review.findings) {
    if (
      ["high", "critical"].includes(finding.severity) && !finding.resolution &&
      (!finding.requirement || !finding.mechanism || !finding.evidence?.length)
    ) {
      throw new Error(
        `Blocking finding ${finding.id} needs a requirement, failure mechanism and source evidence`,
      );
    }
    let seen = false;
    let closed = false;
    let downgraded = false;
    let severity: (typeof Severities)[number] | undefined;
    const oldEvidence: string[] = [];
    for (const entry of history) {
      if (!entry.review) continue;
      const prior = applyDispositions(
        entry.review.findings,
        entry.adjudications,
        entry.reviewFingerprint,
      )
        .find((f) => f.id === finding.id);
      if (prior) {
        seen = true;
        closed = !!prior.resolution;
        severity = prior.severity;
        downgraded ||= prior.severity !==
          entry.review.findings.find((f) => f.id === finding.id)!.severity;
        oldEvidence.push(
          ...(prior.evidence ?? []),
          ...(prior.reopening?.evidence ?? []),
        );
      } else if (seen) closed = true;
      oldEvidence.push(...entry.adjudications.flatMap((a) =>
        a.dispositions
          .filter((d) => d.findingId === finding.id).flatMap((d) => d.evidence)
      ));
    }
    // Escalating an open finding is ordinary review; only exceeding a
    // controller downgrade reopens its disposition.
    const raised = downgraded && severity !== undefined &&
      Severities.indexOf(finding.severity) > Severities.indexOf(severity);
    if (
      (closed || raised) && !finding.resolution &&
      (!finding.reopening ||
        !finding.reopening.evidence.some((e) => !oldEvidence.includes(e)))
    ) {
      throw new Error(
        `Reopening ${finding.id} requires new evidence and a rationale addressing its prior disposition`,
      );
    }
  }
}

export const LifecycleStepSchema = z.enum([
  "triage",
  "plan",
  "review_plan",
  "approve",
  "implement",
  "review_code",
  "review_ux",
  "ready",
  "merge",
  "summarize",
]);
export const RollbackInputSchema = z.object({
  step: LifecycleStepSchema,
  request: UserRequestSchema,
}).strict();

/** Rewind decisions, not source files or Git refs. Earlier evidence remains required. */
export function rollbackState(
  current: LifecycleState,
  step: z.infer<typeof LifecycleStepSchema>,
  id: string,
): LifecycleState {
  const state = StateSchema.parse(current);
  // Revoke this generation's consent, retaining the operation UUID, authorization
  // history and even uncertain effects for guarded recovery after re-completion.
  if (state.closeout) state.closeout.decision = "invalidated";
  const index = LifecycleStepSchema.options.indexOf(
    LifecycleStepSchema.parse(step),
  );
  delete state.automaticRepairRounds;
  delete state.repairReviewBase;
  const required = [
    state.plan,
    // Adopted work skipped plan review. Only steps past approval accept that.
    state.planReview ?? (index >= 4 ? adoptedPlan(state) : undefined),
    state.approval,
    state.implementation,
    state.codeReview,
    state.uxReview,
    state.mergeAuthorization,
    state.receipt,
  ];
  if (index >= 8 && state.receipt) {
    archivePlanning(state);
    state.rollbackId = z.uuid().parse(id);
    delete state.outcome;
    delete state.lastFailure;
    delete state.attempt;
    state.outcomeRollback = true;
    state.phase = "merged";
    return state;
  }
  for (let previous = 0; previous < index - 1; previous++) {
    if (!required[previous]) {
      throw new Error(
        `Cannot restart ${step}: missing ${
          LifecycleStepSchema.options[previous + 1]
        } evidence`,
      );
    }
  }
  if (
    step === "review_ux" &&
    (state.codeReview?.planVersion !== state.plan?.version ||
      state.approval?.planVersion !== state.plan?.version ||
      state.implementation?.head !== reviewedHead(state))
  ) {
    throw new Error(
      "Restart review_code first: technical evidence no longer matches the approved implementation",
    );
  }
  if (index >= 7) requireCurrentReviews(state, state.implementation?.head);
  archivePlanning(state);
  if (index <= 6) {
    archiveReviews(
      state,
      `rollback to ${step}`,
      index === 6 ? "review_ux" : undefined,
    );
  }
  state.rollbackId = z.uuid().parse(id);
  delete state.outcome;
  delete state.outcomeRollback;
  delete state.lastFailure;
  delete state.attempt;
  delete state.receipt;
  if (index <= 7) delete state.mergeAuthorization;
  if (index <= 6) {
    delete state.uxReview;
    delete state.reviewReplay?.ux;
    delete state.verification;
  }
  if (index <= 5) {
    delete state.reviewReplay;
    delete state.codeReview;
    delete state.verification;
    if (state.implementation) delete state.implementation.head;
  }
  if (index <= 3) delete state.approval;
  if (index <= 2) delete state.planReview;
  if (index <= 1) delete state.plan;
  if (index === 0) delete state.classification;
  // Keep the worktree/branch binding, including dirty work, for subsequent attempts.
  const phases = [
    "planning",
    "planning",
    "planning",
    "planning",
    "approved",
    "implementing",
    "implementing",
    "implementing",
    "ready",
    "merged",
  ] as const;
  state.phase = step === "implement" && state.implementation
    ? "implementing"
    : phases[index];
  return StateSchema.parse(state);
}

/** The behavior adapter and pure transition layer share the same public input contract. */
export const ActionSchemas = {
  triage: StateSchema.shape.classification.unwrap().strict(),
  plan: PlanContentSchema.superRefine((plan, context) => {
    const schema = plan.constraints ? DraftSchema : DetailedPlanSchema;
    const result = schema.safeParse(plan);
    if (!result.success) {
      for (const issue of result.error.issues) context.addIssue({ ...issue });
    }
  }),
  review_plan: ReviewWithRevisionSchema.partial({
    revisedPlan: true,
    checks: true,
  }),
  adjudicate_plan: AdjudicationSchema,
  approve: ApprovalInputSchema,
  adopt: z.object({
    request: UserRequestSchema,
    worktree: Text,
    branch: Text,
    commit: Commit,
    plan: DetailedPlanSchema,
    focusedChecks: z.literal(true).optional(),
  }).strict(),
  implement: ImplementationSchema.omit({ head: true }).strict(),
  review_code: CodeReviewSchema,
  review_ux: UxReviewSchema,
  decide_review: ReviewDecisionSchema,
  plan_review_fixes: RepairPlanSchema,
  approve_review_fixes: z.object({
    id: z.uuid(),
    handoffId: z.uuid(),
    request: UserRequestSchema,
  }).strict(),
  implement_review_fixes: RepairResultSchema,
  verify: z.object({ verification: VerificationSchema }).strict(),
  ready: z.object({ commit: Commit, mergeRequest: Text }).strict(),
  begin_merge: z.object({ attempt: AttemptSchema }).strict(),
  // Optional when a failed verification or merge attempt is recorded.
  repair: z.object({ reason: Text.optional() }).strict(),
  merged: z.object({ receipt: ReceiptSchema }).strict(),
  done: StateSchema.shape.outcome.unwrap().strict(),
};

export function createState(
  issue: Issue,
  workerWorktree?: string,
  workerAgent?: z.infer<typeof WorkerSelectionSchema>,
): LifecycleState {
  return StateSchema.parse({
    issue,
    workerWorktree,
    workerAgent,
    phase: "planning",
    planVersion: 0,
  });
}

function requirePhase(
  state: LifecycleState,
  phases: LifecycleState["phase"][],
): void {
  if (!phases.includes(state.phase)) {
    throw new Error(
      `Operation requires ${phases.join(" or ")}; issue is ${state.phase}`,
    );
  }
}

function requirePlan(state: LifecycleState, version?: number): Plan {
  if (
    !state.plan || (version !== undefined && state.plan.version !== version)
  ) {
    throw new Error("Evidence must reference the current plan version");
  }
  return state.plan;
}

/** Plan findings that block approval unless resolved or deferred by the user. */
export function blockingPlanFindings(
  findings: z.infer<typeof FindingsSchema>,
) {
  return findings.filter((finding) =>
    !finding.resolution && (["critical", "high"].includes(finding.severity) ||
      (finding.severity === "medium" && finding.mechanism &&
        finding.evidence?.length))
  );
}

/**
 * The adoption that recorded the current plan, until that plan gets a real
 * review (an explicit rollback to review_plan restores the skipped stage).
 */
export function adoptedPlan(state: LifecycleState) {
  return state.plan && !state.planReview &&
      state.adoption?.planVersion === state.plan.version
    ? state.adoption
    : undefined;
}

/** The current plan's deferred findings, when its approval recorded any. */
export function deferredPlanFindings(state: LifecycleState) {
  return state.approval?.planVersion === state.plan?.version
    ? state.approval?.deferredFindings
    : undefined;
}

/** Checks and authorization always target the actual checkout, including after a clean rebase. */
export function reviewedHead(state: LifecycleState) {
  return state.reviewReplay?.rebased ?? state.codeReview?.commit;
}

function replayMatches(
  review: { commit: string; baseline?: GitBaseline },
  proof: z.infer<typeof ReviewReplay>,
) {
  return proof.from === review.commit && proof.from === review.baseline?.head &&
    proof.base === review.baseline.mergeBase && proof.onto !== proof.base &&
    proof.rebased !== proof.from;
}

/** A UX-only rollback can review the new checkout alongside retained technical evidence. */
export function requireCurrentCodeReview(
  state: LifecycleState,
  commit?: string,
): void {
  const plan = requirePlan(state);
  const technical = state.codeReview;
  const replay = state.reviewReplay;
  if (
    !technical || technical.planVersion !== plan.version ||
    state.approval?.planVersion !== plan.version ||
    (replay && !replayMatches(technical, replay)) ||
    state.implementation?.head !== reviewedHead(state) ||
    (commit !== undefined && commit !== reviewedHead(state))
  ) {
    throw new Error(
      "Current code review must match the reviewed commit and approved plan",
    );
  }
  const ux = state.uxReview;
  if (
    ux && (ux.planVersion !== plan.version ||
      (replay?.ux
        ? !replayMatches(ux, replay.ux) || replay.ux.onto !== replay.onto ||
          replay.ux.rebased !== replay.rebased || replay.ux.tree !== replay.tree
        : ux.commit !== technical.commit && ux.commit !== reviewedHead(state)))
  ) {
    throw new Error(
      "Current UX review must match the reviewed commit and approved plan; rollback to review_ux and drive, or repair an unlanded active attempt first",
    );
  }
}

export function hasCurrentCodeReview(state: LifecycleState) {
  try {
    requireCurrentCodeReview(state);
    return true;
  } catch {
    return false;
  }
}

/** Only carry or pin reviews with a known baseline for each source commit. */
export function canReplayReviews(state: LifecycleState) {
  const { codeReview: code, uxReview: ux, reviewReplay: replay } = state;
  if (
    !code?.baseline || code.baseline.head !== code.commit ||
    !hasCurrentCodeReview(state)
  ) return false;
  if (!ux) return true;
  if (ux.baseline?.head !== ux.commit) return false;
  // Independent proofs already bind both merge bases to the same tree.
  return !!replay?.ux || ux.baseline.mergeBase ===
      (ux.commit === code.commit ? code.baseline.mergeBase : replay?.onto);
}

/** All unlanded advancement paths require the same pair of current reviews. */
export function requireCurrentReviews(
  state: LifecycleState,
  commit?: string,
): void {
  requireCurrentCodeReview(state, commit);
  if (!state.uxReview) {
    throw new Error(
      "Current UX review must match the reviewed commit and approved plan; rollback to review_ux and drive, or repair an unlanded active attempt first",
    );
  }
}

/**
 * Decisions are scoped to the exact current reviews, requirements and rollback.
 * Before UX review runs, that is the code review alone.
 */
export function codeReviewFingerprint(state: LifecycleState): string {
  requireCurrentCodeReview(state);
  return aliasedFingerprint(state, codeReviewDigest(state));
}
/** The digest of the code review fingerprint's input, never aliased or checked. */
export function codeReviewDigest(state: LifecycleState): string {
  return sha256Json({
    digest: state.issue.digest,
    rollbackId: state.rollbackId,
    plan: state.plan,
    technical: state.codeReview,
    ux: state.uxReview,
  });
}
export function outstandingReviewFindings(state: LifecycleState) {
  return (["review_code", "review_ux"] as const).flatMap((role) =>
    (role === "review_code" ? state.codeReview : state.uxReview)?.findings
      .filter((finding) => !finding.resolution)
      .map((finding) => ({ role, findingId: finding.id, finding })) ?? []
  );
}
/** Unresolved findings at a severity that starts a repair round. */
export function blockingReviewFindings(state: LifecycleState) {
  return outstandingReviewFindings(state).filter((f) =>
    !isFollowUpSeverity(f.finding.severity)
  );
}
export const AUTO_REPAIR_ROUNDS = 3;
export function automaticRepairCount(state: LifecycleState) {
  return state.automaticRepairRounds ??
    (state.reviewDecisions ?? []).filter((d) =>
      d.source === "auto_repair" && d.planVersion === state.planVersion &&
      d.rollbackId === state.rollbackId
    ).length;
}
export function activeReviewFix(state: LifecycleState) {
  const decision = state.reviewDecisions?.at(-1);
  return decision?.repair.length && !decision.result && state.codeReview &&
      decision.reviewFingerprint === codeReviewFingerprint(state)
    ? decision
    : undefined;
}
export function decisionReview(
  decision: z.infer<typeof ReviewFixSchema>,
  role: "review_code" | "review_ux",
) {
  return role === "review_code" ? decision.codeReview : decision.uxReview;
}
/** Identity of a finding in the review a decision recorded. */
function decidedFindingIdentity(
  state: LifecycleState,
  decision: z.infer<typeof ReviewFixSchema>,
  ref: z.infer<typeof FindingRefSchema>,
) {
  const review = decisionReview(decision, ref.role);
  const finding = review?.findings.find((f) => f.id === ref.findingId);
  if (!review || !finding) return undefined;
  return {
    finding,
    identity: finding.origin ?? {
      issue: `${state.issue.workspace}/${state.issue.itemId}`,
      role: ref.role,
      reviewFingerprint: implementationReviewFingerprint(
        state,
        ref.role,
        review,
      ),
      findingId: finding.id,
    },
  };
}
/**
 * Findings of a delta re-review that an earlier decision in this generation and
 * rollback already ignored, reported again unchanged: persisting, not reopened,
 * and no more severe. A full review asks again.
 */
export function carriedIgnores(state: LifecycleState) {
  const generation = planningGeneration(state);
  const ignored = (state.reviewDecisions ?? []).filter((d) =>
    d.generation === generation && d.rollbackId === state.rollbackId &&
    d.planVersion === state.plan?.version
  ).flatMap((d) =>
    d.ignore.flatMap((ref) => {
      const decided = decidedFindingIdentity(state, d, ref);
      return decided ? [decided] : [];
    })
  );
  return outstandingReviewFindings(state).filter(({ role, finding }) => {
    const review = role === "review_code" ? state.codeReview : state.uxReview;
    if (review?.scope?.kind !== "delta" || !finding.origin) return false;
    if (finding.reopening) return false;
    const key = identityKey(finding.origin);
    const persists = review.priorFindings?.some((o) =>
      identityKey(o.finding) === key && o.outcome === "persists"
    );
    return persists && ignored.some((i) =>
      identityKey(i.identity) === key &&
      Severities.indexOf(finding.severity) <=
        Severities.indexOf(i.finding.severity)
    );
  });
}
/**
 * Ignores that apply to the current reviews: those decided against them, and
 * code findings ignored before this UX review ran against the same code review.
 */
function currentIgnores(state: LifecycleState) {
  const fingerprint = codeReviewFingerprint(state);
  const codeStage = state.uxReview
    ? codeReviewFingerprint({ ...state, uxReview: undefined })
    : undefined;
  return (state.reviewDecisions ?? []).flatMap((d) =>
    d.reviewFingerprint === fingerprint
      ? d.ignore
      : d.reviewFingerprint === codeStage
      ? d.ignore.filter((ref) => ref.role === "review_code")
      : []
  );
}
/** Blocking findings the user has neither ignored nor had carried forward. */
export function pendingReviewFindings(state: LifecycleState) {
  const ignored = currentIgnores(state);
  const carried = carriedIgnores(state);
  return blockingReviewFindings(state).filter((ref) =>
    !ignored.some((item) =>
      item.role === ref.role && item.findingId === ref.findingId
    ) &&
    !carried.some((item) =>
      item.role === ref.role && item.findingId === ref.findingId
    )
  );
}
/** A standing request cannot settle a repair worker's scope objection. */
export function contestedRepairs(state: LifecycleState) {
  const generation = planningGeneration(state);
  return pendingReviewFindings(state).flatMap(
    ({ role, findingId, finding }) => {
      if (!finding.origin) return [];
      const key = identityKey(finding.origin);
      const decision = state.reviewDecisions?.findLast((d) =>
        d.generation === generation && d.planVersion === state.planVersion &&
        d.rollbackId === state.rollbackId && d.result &&
        d.repair.some((r) => r.role === role && r.findingId === findingId)
      );
      const response = decision?.result?.responses?.find((r) =>
        identityKey(r.finding) === key
      );
      return response && response.status !== "addressed" ? [response] : [];
    },
  );
}
export function requireReviewAcceptance(state: LifecycleState) {
  requireCurrentReviews(state);
  if (activeReviewFix(state) || pendingReviewFindings(state).length) {
    throw new Error(
      "Present review findings and obtain the user's decision before continuing",
    );
  }
}
/** Follow-ups of the current requirements that remain deferred at low severity. */
export function activeFollowUps(state: LifecycleState) {
  const follow = state.reviewFollowUps ?? [];
  if (!follow.length) return [];
  // A repair selected against the review that reported this form defers it to
  // that repair; a later review that reports it again makes it a follow-up again.
  const repaired = (state.reviewDecisions ?? []).flatMap((d) =>
    d.repair.map((r) => ({ ...r, commit: decisionReview(d, r.role)?.commit }))
  );
  const fixed = new Set(
    priorImplementationFindings(state).filter((r) => r.fixed).map((r) =>
      identityKey(r.ref)
    ),
  );
  return follow.filter((f) =>
    f.issueDigest === state.issue.digest &&
    isFollowUpSeverity(f.detail.severity) && !f.detail.resolution &&
    !fixed.has(identityKey(f.finding)) &&
    !repaired.some((r) =>
      r.role === f.finding.role && r.findingId === f.finding.findingId &&
      r.commit === f.commit
    )
  );
}
/** Whether a follow-up is a finding of the current reviews that decide-review accepts. */
export function selectableFollowUp(state: LifecycleState, f: ReviewFollowUp) {
  return outstandingReviewFindings(state).some((o) =>
    o.role === f.finding.role && o.findingId === f.finding.findingId
  );
}
/**
 * Record the current review's unresolved findings as follow-ups when their
 * severity defers them, and refresh the reported form of known ones.
 */
function recordFollowUps(
  state: LifecycleState,
  role: "review_code" | "review_ux",
) {
  const review = role === "review_code" ? state.codeReview : state.uxReview;
  if (!review) return;
  const fingerprint = implementationReviewFingerprint(state, role, review);
  const follow = state.reviewFollowUps ?? [];
  for (const record of priorImplementationFindings(state)) {
    if (record.sourceReview !== fingerprint || record.ref.role !== role) {
      continue;
    }
    const key = identityKey(record.ref);
    const known = follow.find((f) => identityKey(f.finding) === key);
    if (known) {
      known.detail = structuredClone(record.finding);
      known.commit = review.commit;
    } else if (
      isFollowUpSeverity(record.finding.severity) && !record.finding.resolution
    ) {
      follow.push({
        finding: record.ref,
        issueDigest: state.issue.digest,
        commit: review.commit,
        detail: structuredClone(record.finding),
      });
    }
  }
  if (follow.length) state.reviewFollowUps = follow;
}
/**
 * Delta scope for a re-review after a repair pass: the role's last review in
 * this generation, rollback and plan supplies the base. Git must establish
 * the repair diff from that commit or its clean replay to the accepted HEAD.
 */
export function reviewScope(
  state: LifecycleState,
  role: "review_code" | "review_ux",
  baseline: z.infer<typeof GitBaseline> | undefined,
  policy: "unmarked" | "original" | "bounded" = "bounded",
): z.infer<typeof ReviewScope> {
  const full = { kind: "full" as const };
  const plan = state.plan;
  if (
    !plan || !baseline?.previousHead || !baseline.deltaPaths?.length ||
    (baseline.replay
      ? policy !== "bounded" || baseline.ancestry !== "divergent" ||
        baseline.replay.from !== baseline.previousHead ||
        baseline.replay.onto !== baseline.mergeBase ||
        baseline.replay.rebased === baseline.head
      : baseline.ancestry !== "descendant")
  ) return full;
  const generation = planningGeneration(state);
  const current = role === "review_code" ? state.codeReview : state.uxReview;
  const archived = state.reviewHistory?.findLast((h) =>
    h.role === role && h.issueDigest === state.issue.digest &&
    h.generation === generation && h.rollbackId === state.rollbackId
  );
  const prior = current ?? archived?.review;
  if (
    !prior || prior.planVersion !== plan.version ||
    prior.commit !== baseline.previousHead
  ) return full;
  // Recompute saved assignments with their original dispatch rules.
  if (policy !== "unmarked") {
    // The feature diff starts at the merge base. An independent advance of
    // main cannot change the repair's parent or the code under review.
    const mainMoved = prior.baseline?.main !== baseline.main;
    const changed = mainMoved || !!baseline.replay;
    if (
      current || !archived || !prior.baseline ||
      state.approval?.planVersion !== plan.version ||
      state.planVersion !== plan.version ||
      prior.baseline.head !== prior.commit ||
      prior.baseline.mergeBase !==
        (baseline.replay?.base ?? baseline.mergeBase) ||
      (mainMoved && policy !== "bounded") ||
      baseline.baselineChanged !== changed ||
      baseline.baselineComparison !== (changed ? "changed" : "same") ||
      (!baseline.delta && !baseline.deltaRef?.bytes) ||
      archived.fingerprint !==
        implementationReviewFingerprint(state, role, prior)
    ) return full;
  }
  // A rebase between reviews proves the entire repaired result. The UX
  // baseline independently proves the prefix preceding the repair.
  const replay = role === "review_ux" && policy === "bounded"
    ? state.reviewReplay
    : undefined;
  if (
    replay &&
    (!hasCurrentCodeReview(state) || replay.rebased !== baseline.head ||
      replay.onto !== baseline.mergeBase)
  ) return full;
  const result = replay?.from ?? baseline.head;
  const base = baseline.replay?.rebased ?? prior.commit;
  if (state.repairReviewBase) {
    if (
      policy !== "bounded" || state.repairReviewBase.replayOnly ||
      !state.lastFailure ||
      state.repairReviewBase.result !== result ||
      state.repairReviewBase[role] !== archived?.fingerprint
    ) return full;
    // A UX review dispatched beside the technical one has no result to compare.
    // Drive pairs them only when both assignments have the same delta base.
    if (role === "review_ux" && state.codeReview) {
      const code = state.codeReview;
      if (code.scope?.kind !== "delta" || code.commit !== result) return full;
      // After a replay the two prefixes have different commit IDs. Check
      // the technical scope against its own captured repair diff.
      const technicalBase = replay
        ? code.baseline?.replay?.rebased ?? code.baseline?.previousHead
        : base;
      if (code.scope.base !== technicalBase) return full;
    }
  } else {
    const fix = state.reviewDecisions?.at(-1);
    if (
      !fix?.result || fix.planVersion !== plan.version ||
      fix.result.commit !== result
    ) return full;
    if (policy !== "unmarked") {
      const source = decisionReview(fix, role);
      if (
        !source || state.implementation?.head !== baseline.head ||
        fix.generation !== generation || fix.rollbackId !== state.rollbackId ||
        source.commit !== prior.commit ||
        archived?.fingerprint !==
          implementationReviewFingerprint(state, role, source) ||
        fix.reviewFingerprint !==
          aliasedFingerprint(
            state,
            codeReviewDigest({
              ...state,
              codeReview: fix.codeReview,
              uxReview: fix.uxReview,
            }),
          )
      ) return full;
    }
  }
  return {
    kind: "delta",
    base,
    paths: baseline.deltaPaths,
    findings: priorFindingObligations(state, role).map((p) => p.ref),
  };
}
/** Original checks plus every completed repair's focused checks, with unique log IDs. */
export function verificationPlan(state: LifecycleState): Plan {
  const plan = requirePlan(state);
  const repairs = (state.reviewDecisions ?? []).filter((d) =>
    d.planVersion === plan.version && d.result
  ).map((d) => ({
    id: d.id,
    checks: [...approvedLegacyRepairChecks(d), ...(d.result!.checks ?? [])],
  })).filter((d) => d.checks.length);
  if (!repairs.length) return plan;
  return {
    ...plan,
    checks: [
      ...(plan.checks ?? []),
      ...repairs.flatMap((d) =>
        d.checks.map((check, index) => ({
          ...check,
          id: `${d.id}-${index}`,
        }))
      ),
    ],
  };
}

function checkSpecs(checks: Check[]): Check[] {
  return checks.map(({ id, command, covers }) => ({ id, command, covers }));
}

/** Use the exact effective list that passed verification before ready. */
export function focusedMergeInput(
  state: LifecycleState,
  attempt: z.infer<typeof AttemptSchema>,
) {
  if (!state.approval?.focusedChecks && !attempt.focusedVerificationId) {
    return undefined;
  }
  const verification = state.verification;
  const approved = verificationPlan(state).checks;
  if (
    !state.approval?.focusedChecks || attempt.skipCiRequest ||
    attempt.bootstrapPin || !verification?.focusedChecks ||
    verification.bootstrap || verification.baseline ||
    verification.status !== "passed" ||
    verification.id !== attempt.focusedVerificationId ||
    verification.commit !== attempt.originalHead ||
    verification.branch !== state.implementation?.branch ||
    verification.planVersion !== state.approval.planVersion ||
    !approved?.length ||
    JSON.stringify(checkSpecs(verification.checks)) !==
      JSON.stringify(checkSpecs(approved))
  ) {
    throw new Error(
      "A focused merge requires the matching approved verification and cannot use a CI waiver",
    );
  }
  return {
    request: state.approval.request,
    verificationId: verification.id,
    checks: checkSpecs(verification.checks),
  };
}

/** Repair checks augment the legacy reviewer gate rather than discarding failures. */
export function implementationMergeGate(
  state: LifecycleState,
  dispatch?: { pin?: string },
): MergeGate {
  if (!state.codeReview) {
    throw new Error("Record a code review before verifying");
  }
  // State transitions can read the recorded result. Live drive requires a result
  // from its own dispatch, including an absent pin for ordinary verification.
  const verification =
    state.verification?.focusedChecks === state.approval?.focusedChecks &&
      (!dispatch || state.verification?.bootstrap?.pin === dispatch.pin)
      ? state.verification
      : undefined;
  const target = { ...state.codeReview, commit: reviewedHead(state)! };
  const original = mergeGate(
    requirePlan(state),
    target,
    verification,
    state.uxReview,
  );
  if (original.kind === "legacy" && original.failedPreliminary) return original;
  return mergeGate(
    verificationPlan(state),
    target,
    verification,
    state.uxReview,
  );
}

/** The recorded failure of the active merge attempt, if it has one. */
export function activeMergeFailure(
  state: LifecycleState,
): MergeFailure | undefined {
  const id = state.attempt?.id;
  return id
    ? state.mergeFailures?.find((failure) => failure.attemptId === id)
    : undefined;
}

export function describeMergeFailure(failure: MergeFailure): string {
  return `Merge attempt ${failure.attemptId} failed: ${failure.summary}` +
    (failure.log ? `; log: ${failure.log}` : "");
}

/**
 * Record the active attempt's failed receipt once. A retry of the same failed
 * attempt keeps the original evidence instead of its "create a new attempt" error.
 */
export function recordMergeFailure(
  current: LifecycleState,
  failure: MergeFailure,
): LifecycleState {
  const state = StateSchema.parse(current);
  const parsed = MergeFailureSchema.parse(failure);
  if (
    !state.attempt || parsed.attemptId !== state.attempt.id ||
    parsed.originalCommit !== state.attempt.originalHead
  ) {
    throw new Error("Merge failure must belong to the active attempt");
  }
  if (activeMergeFailure(state)) return state;
  state.mergeFailures = [...(state.mergeFailures ?? []), parsed];
  state.lastFailure = describeMergeFailure(parsed);
  return state;
}

function clearReview(state: LifecycleState): void {
  archiveReviews(state, "review invalidated");
  delete state.repairReviewBase;
  delete state.reviewReplay;
  delete state.codeReview;
  delete state.uxReview;
  delete state.verification;
  delete state.mergeAuthorization;
  delete state.attempt;
  if (state.implementation) delete state.implementation.head;
}

const REFRESHABLE_PHASES: LifecycleState["phase"][] = [
  "triaging",
  "classified",
  "planning",
  "approved",
  "implementing",
  "ready",
];
const MAX_CHANGE_LINES = 40;

/** A changed Agenda description invalidates every decision based on its old contents. */
export function refreshIssue(
  current: LifecycleState,
  issue: Issue,
): LifecycleState {
  const state = StateSchema.parse(current);
  const next = IssueSchema.parse(issue);
  if (
    next.workspace !== state.issue.workspace ||
    next.itemId !== state.issue.itemId
  ) {
    throw new Error("Cannot replace an issue with a different Agenda identity");
  }
  if (next.digest === state.issue.digest) return state;
  requirePhase(state, REFRESHABLE_PHASES);
  if (state.attempt) {
    throw new Error(
      "Repair the active merge attempt before refreshing its issue",
    );
  }
  archivePlanning(state);
  archiveReviews(state, "requirements changed");
  const context = planningContext(state);
  context.generation += 1;
  context.initialPlanVersion = state.planVersion;
  context.automaticRevisionConsumed = false;
  delete state.automaticRepairRounds;
  if (state.closeout) state.closeout.decision = "invalidated";
  state.issue = next;
  state.phase = "planning";
  delete state.classification;
  delete state.plan;
  delete state.planReview;
  delete state.approval;
  delete state.lastFailure;
  delete state.codeReview;
  delete state.uxReview;
  clearReview(state);
  return state;
}

/**
 * What refreshing to a changed Agenda item would change and void. Drive only
 * refreshes automatically before any human authorization exists.
 */
export function refreshImpact(state: LifecycleState, issue: Issue): {
  automatic: boolean;
  refreshable: boolean;
  changes: string[];
  invalidates: string[];
} {
  const changes: string[] = [];
  if (issue.text !== state.issue.text) {
    changes.push(`Title: "${state.issue.text}" -> "${issue.text}"`);
  }
  if (issue.note !== state.issue.note) {
    const lines = (note: string) =>
      note.split("\n").map((line) => line.trim()).filter(Boolean);
    const before = lines(state.issue.note);
    const after = lines(issue.note);
    const diff = [
      ...before.filter((line) => !after.includes(line)).map((line) =>
        `- ${line}`
      ),
      ...after.filter((line) => !before.includes(line)).map((line) =>
        `+ ${line}`
      ),
    ];
    if (!diff.length) diff.push("Note whitespace or line order changed");
    changes.push(...diff.slice(0, MAX_CHANGE_LINES));
    if (diff.length > MAX_CHANGE_LINES) {
      changes.push(`(+${diff.length - MAX_CHANGE_LINES} more lines)`);
    }
  }
  if (!changes.length) {
    changes.push("Agenda digest changed with identical title and note");
  }
  // Only authorizations that still bind current evidence: earlier generations'
  // decisions and revoked closeouts are already history.
  const invalidates: string[] = [];
  if (state.approval) {
    invalidates.push(
      `plan approval for version ${state.approval.planVersion}: "${state.approval.request}"`,
    );
  }
  for (const decision of state.reviewDecisions ?? []) {
    if (!state.plan || decision.planVersion !== state.plan.version) continue;
    invalidates.push(`review decision ${decision.id}: "${decision.request}"`);
    if (decision.approval) {
      invalidates.push(
        `repair-plan approval for ${decision.id}: "${decision.approval}"`,
      );
    }
  }
  if (state.mergeAuthorization) {
    invalidates.push(
      `merge authorization for ${state.mergeAuthorization.commit}: "${state.mergeAuthorization.request}"`,
    );
  }
  if (
    state.closeout?.authorizedRequest &&
    state.closeout.decision !== "invalidated"
  ) {
    invalidates.push(`closeout consent: "${state.closeout.authorizedRequest}"`);
  }
  if (state.verification?.status === "passed") {
    invalidates.push(`passed verification ${state.verification.id}`);
  }
  const refreshable = REFRESHABLE_PHASES.includes(state.phase) &&
    !state.attempt;
  return {
    automatic: refreshable &&
      ["triaging", "classified", "planning"].includes(state.phase) &&
      !invalidates.length,
    refreshable,
    changes,
    invalidates,
  };
}

/** Pure transitions: callers persist the returned value after validating external effects. */
export function transition(
  current: LifecycleState,
  action: string,
  args: unknown,
): LifecycleState {
  const state = StateSchema.parse(current);
  if (state.attempt && !["merged", "repair"].includes(action)) {
    throw new Error("Finish or repair the active merge attempt first");
  }
  switch (action) {
    case "triage": {
      requirePhase(
        state,
        state.plan
          ? ["triaging", "classified"]
          : ["triaging", "classified", "planning"],
      );
      state.classification = ActionSchemas.triage.parse(args);
      state.phase = "classified";
      break;
    }
    case "plan": {
      requirePhase(state, [
        "triaging",
        "classified",
        "planning",
        "approved",
        "implementing",
        "ready",
      ]);
      const content = ActionSchemas.plan.parse(args);
      archiveReviews(state, "plan revised");
      archivePlanning(state);
      const context = planningContext(state);
      if (!initialPlanning(state)) context.automaticRevisionConsumed = true;
      if (content.revision) {
        context.acceptedDecisions = [
          ...new Set([
            ...context.acceptedDecisions,
            ...content.revision.acceptedDecisions,
          ]),
        ];
      }
      delete state.automaticRepairRounds;
      state.planVersion += 1;
      state.plan = { ...content, version: state.planVersion };
      state.phase = "planning";
      delete state.planReview;
      delete state.approval;
      delete state.lastFailure;
      delete state.codeReview;
      delete state.uxReview;
      clearReview(state);
      break;
    }
    case "review_plan": {
      requirePhase(state, ["planning"]);
      const review = ActionSchemas.review_plan.parse(args);
      const draft = requirePlan(state, review.planVersion);
      if (draft.constraints) {
        if (state.planReview) {
          throw new Error("The plan already had its correctness pass");
        }
        const { revisedPlan, checks, findings } = CheckedReviewSchema.parse(
          review,
        );
        // Record the corrected version and its review atomically. The worker
        // names the input version, never the version it is about to create.
        archivePlanning(state);
        state.planVersion++;
        state.plan = PlanSchema.parse({
          ...revisedPlan,
          checks,
          version: state.planVersion,
        });
        state.planReview = { planVersion: state.planVersion, findings };
        break;
      }
      archivePlanning(state);
      state.planReview = PlanReviewSchema.parse(review);
      break;
    }
    case "adjudicate_plan": {
      requirePhase(state, ["planning"]);
      const adjudication = AdjudicationSchema.parse(args);
      requirePlan(state, adjudication.planVersion);
      if (
        !state.planReview ||
        adjudication.reviewFingerprint !== reviewFingerprint(state)
      ) {
        throw new Error(
          "Adjudication must reference the current review fingerprint; stale evidence",
        );
      }
      if (
        state.planningContext?.adjudications.some((previous) =>
          JSON.stringify(previous) === JSON.stringify(adjudication)
        )
      ) break;
      const findings = effectivePlanFindings(state);
      for (const disposition of adjudication.dispositions) {
        const finding = findings.find((f) => f.id === disposition.findingId);
        if (!finding) {
          throw new Error(`Unknown finding ${disposition.findingId}`);
        }
        if (
          disposition.disposition === "downgraded" &&
          Severities.indexOf(disposition.severity!) >=
            Severities.indexOf(finding.severity)
        ) {
          throw new Error("A downgrade must lower the current severity");
        }
      }
      planningContext(state).adjudications.push(adjudication);
      break;
    }
    case "approve": {
      requirePhase(state, ["planning"]);
      const approval = ActionSchemas.approve.parse(args);
      const plan = requirePlan(state, approval.planVersion);
      if (plan.constraints && !plan.checks) {
        throw new Error(
          "A draft needs a correctness review with focused checks before approval",
        );
      }
      if (approval.focusedChecks && !plan.checks?.length) {
        throw new Error("Focused approval requires structured plan checks");
      }
      if (
        !state.planReview ||
        state.planReview.planVersion !== approval.planVersion
      ) {
        throw new Error("The current plan needs a review before approval");
      }
      const findings = effectivePlanFindings(state);
      const blocking = blockingPlanFindings(findings);
      const { deferFindings, ...granted } = approval;
      if (deferFindings) {
        // Only an explicit user decision bound to this exact review defers findings.
        if (deferFindings.reviewFingerprint !== reviewFingerprint(state)) {
          throw new Error(
            "Plan finding deferral must reference the current review fingerprint; the decision is stale",
          );
        }
        for (const id of deferFindings.findingIds) {
          if (!findings.some((f) => f.id === id && !f.resolution)) {
            throw new Error(`Unknown or resolved plan finding ${id}`);
          }
        }
      }
      const undecided = blocking.filter((f) =>
        !deferFindings?.findingIds.includes(f.id)
      );
      if (undecided.length) {
        throw new Error(
          `Resolve blocking findings first: ${
            undecided.map((f) => f.id).join(", ")
          }. Only the user can decide the plan is sufficient anyway: approve --handoff <id> --request '<their direction>' with --ignore review_plan/<id> for each finding (or --ignore-remaining) defers them, unresolved, to implementation review`,
        );
      }
      state.approval = {
        ...granted,
        ...(deferFindings
          ? {
            deferredFindings: {
              handoffId: deferFindings.handoffId,
              reviewFingerprint: deferFindings.reviewFingerprint,
              findings: findings.filter((f) =>
                deferFindings.findingIds.includes(f.id)
              ),
            },
          }
          : {}),
      };
      state.phase = "approved";
      break;
    }
    case "adopt": {
      requirePhase(state, ["planning"]);
      const { plan, request, worktree, branch, commit, focusedChecks } =
        ActionSchemas.adopt.parse(args);
      if (state.plan) {
        throw new Error(
          "Adoption requires an issue without a current plan; run drive to continue this lifecycle",
        );
      }
      if (state.closeout?.authorizedRequest) {
        throw new Error("Closeout already started for this issue's worktree");
      }
      if (state.workerWorktree !== worktree) {
        throw new Error("Adoption must use the recorded worker worktree");
      }
      if (
        state.implementation &&
        (state.implementation.worktree !== worktree ||
          state.implementation.branch !== branch)
      ) {
        throw new Error(
          "Adoption must remain in its existing worktree and branch",
        );
      }
      const next = transition(state, "plan", plan);
      next.approval = {
        planVersion: next.planVersion,
        request,
        ...(focusedChecks ? { focusedChecks } : {}),
      };
      // The recorded head sends drive to review instead of an implementer.
      next.implementation = { worktree, branch, head: commit };
      next.adoption = {
        request,
        worktree,
        branch,
        commit,
        planVersion: next.planVersion,
        skipped: [...ADOPTION_SKIPS],
      };
      next.phase = "implementing";
      return StateSchema.parse(next);
    }
    case "implement": {
      requirePhase(state, ["approved", "implementing"]);
      const implementation = ActionSchemas.implement.parse(args);
      if (
        state.closeout?.authorizedRequest &&
        state.closeout.target.worktree === implementation.worktree
      ) {
        throw new Error(
          "Closeout may have removed this worktree; deliberately select a new valid worktree before implementation",
        );
      }
      if (
        state.closeout?.authorizedRequest &&
        state.closeout.target.worktree !== implementation.worktree
      ) {
        state.workerWorktree = implementation.worktree;
        delete state.implementation;
      }
      const plan = requirePlan(state);
      if (state.approval?.planVersion !== plan.version) {
        throw new Error("Approve the current plan first");
      }
      if (
        state.workerWorktree && state.workerWorktree !== implementation.worktree
      ) {
        throw new Error(
          "Implementation must adopt the recorded worker worktree",
        );
      }
      if (
        state.implementation &&
        (state.implementation.worktree !== implementation.worktree ||
          state.implementation.branch !== implementation.branch)
      ) {
        throw new Error(
          "Implementation must remain in its existing worktree and branch",
        );
      }
      state.implementation = implementation;
      state.phase = "implementing";
      clearReview(state);
      break;
    }
    case "review_code": {
      requirePhase(state, ["implementing", "ready"]);
      const review = ActionSchemas.review_code.parse(args);
      const plan = requirePlan(state, review.planVersion);
      if (
        !state.implementation || state.approval?.planVersion !== plan.version
      ) {
        throw new Error(
          "Code review requires implementation of the approved plan",
        );
      }
      const ids = new Set(review.steps.map((step) => step.id));
      if (
        ids.size !== review.steps.length || ids.size !== plan.steps.length ||
        plan.steps.some((step) => !ids.has(step.id))
      ) {
        throw new Error("Code review must cover every plan step exactly once");
      }
      if (
        review.steps.some((step) =>
          step.status === "deviated" && !step.justification
        )
      ) {
        throw new Error("Each plan deviation needs a justification");
      }
      validateImplementationReview(state, "review_code", review, false);
      const repairBase = state.repairReviewBase;
      clearReview(state);
      if (repairBase && review.scope?.kind === "delta") {
        state.repairReviewBase = repairBase;
      }
      state.codeReview = review;
      state.implementation.head = review.commit;
      recordFollowUps(state, "review_code");
      state.phase = "implementing";
      break;
    }
    case "review_ux": {
      requirePhase(state, ["implementing", "ready"]);
      const review = ActionSchemas.review_ux.parse(args);
      const plan = requirePlan(state, review.planVersion);
      if (
        !state.codeReview || state.codeReview.planVersion !== plan.version ||
        reviewedHead(state) !== review.commit ||
        state.implementation?.head !== review.commit ||
        state.approval?.planVersion !== plan.version
      ) {
        throw new Error(
          "UX review requires current technical review of the same approved implementation commit",
        );
      }
      validateImplementationReview(state, "review_ux", review, false);
      archiveReviews(state, "UX review superseded", "review_ux");
      state.uxReview = review;
      delete state.reviewReplay?.ux;
      delete state.repairReviewBase;
      recordFollowUps(state, "review_ux");
      delete state.verification;
      delete state.mergeAuthorization;
      delete state.attempt;
      state.phase = "implementing";
      break;
    }
    case "decide_review": {
      requirePhase(state, ["implementing", "ready"]);
      if (state.attempt) {
        throw new Error(
          "Repair or roll back the active merge attempt before deciding findings",
        );
      }
      requireCurrentCodeReview(state);
      const decision = ActionSchemas.decide_review.parse(args);
      if (decision.reviewFingerprint !== codeReviewFingerprint(state)) {
        throw new Error("Review decision is stale");
      }
      const existing = state.reviewDecisions?.find((d) => d.id === decision.id);
      if (existing) {
        if (
          JSON.stringify(ReviewDecisionSchema.strip().parse(existing)) !==
            JSON.stringify(decision)
        ) throw new Error("Review decision ID already used");
        break;
      }
      requireCurrentReviews(state);
      if (activeReviewFix(state)) {
        throw new Error(
          "Finish or roll back the selected review repairs first",
        );
      }
      const refs = [...decision.repair, ...decision.ignore];
      if (
        !refs.length ||
        new Set(refs.map((ref) => JSON.stringify(ref))).size !== refs.length
      ) throw new Error("Select distinct review findings to repair or ignore");
      const findings = outstandingReviewFindings(state);
      if (
        refs.some((ref) =>
          !findings.some((f) =>
            f.role === ref.role && f.findingId === ref.findingId
          )
        )
      ) throw new Error("Unknown or resolved review finding");
      if (decision.source === "auto_repair") {
        const rounds = automaticRepairCount(state);
        if (
          rounds >= AUTO_REPAIR_ROUNDS ||
          pendingReviewFindings(state).some((f) => f.finding.reopening) ||
          contestedRepairs(state).length
        ) {
          throw new Error("Explicit review selection required");
        }
        state.automaticRepairRounds = rounds + 1;
      }
      state.reviewDecisions = [...(state.reviewDecisions ?? []), {
        ...decision,
        planVersion: state.plan!.version,
        commit: state.codeReview!.commit,
        codeReview: state.codeReview!,
        ...(state.uxReview ? { uxReview: state.uxReview } : {}),
        generation: planningGeneration(state),
        ...(state.rollbackId ? { rollbackId: state.rollbackId } : {}),
      }];
      delete state.mergeAuthorization;
      state.phase = "implementing";
      break;
    }
    // Legacy: drains repair planners dispatched before planning was retired.
    case "plan_review_fixes": {
      requirePhase(state, ["implementing"]);
      const fix = activeReviewFix(state);
      if (!fix || fix.plan) {
        throw new Error("Select review findings before planning repairs");
      }
      const repairPlan = ActionSchemas.plan_review_fixes.parse(args);
      validateRepairMappings(state, repairPlan, false);
      fix.plan = repairPlan;
      break;
    }
    // Legacy: an approve_review_fixes handoff saved before planning was retired.
    case "approve_review_fixes": {
      requirePhase(state, ["implementing"]);
      const approval = ActionSchemas.approve_review_fixes.parse(args);
      const fix = activeReviewFix(state);
      if (!fix?.plan || fix.id !== approval.id) {
        throw new Error("Approval must match the current review repair plan");
      }
      if (fix.approval && fix.approval !== approval.request) {
        throw new Error("Repair plan already approved");
      }
      fix.approval = approval.request;
      break;
    }
    case "implement_review_fixes": {
      requirePhase(state, ["implementing"]);
      const fix = activeReviewFix(state);
      if (!fix) {
        throw new Error("Select review findings to repair before repairing");
      }
      const result = ActionSchemas.implement_review_fixes.parse(args);
      validateRepairResult(state, result);
      validateRepairResponses(state, result, false);
      fix.result = result;
      clearReview(state);
      state.implementation!.head = fix.result.commit;
      break;
    }
    case "verify": {
      requirePhase(state, ["implementing"]);
      const { verification } = ActionSchemas.verify.parse(args);
      requirePlan(state, verification.planVersion);
      const plan = verificationPlan(state);
      if (
        verification.focusedChecks !== state.approval?.focusedChecks ||
        (verification.focusedChecks &&
          (verification.bootstrap || verification.baseline))
      ) {
        throw new Error(
          "Verification must use the gate selected in plan approval",
        );
      }
      requireReviewAcceptance(state);
      requireCurrentReviews(state, verification.commit);
      if (!plan.checks) {
        throw new Error(
          "This legacy plan has no structured checks to verify; revise the plan to add checks",
        );
      }
      if (
        !state.codeReview || state.codeReview.planVersion !== plan.version ||
        state.approval?.planVersion !== plan.version || !state.implementation
      ) {
        throw new Error(
          "Verification requires a code review of the approved plan's implementation",
        );
      }
      if (
        verification.commit !== reviewedHead(state) ||
        state.implementation.head !== verification.commit ||
        verification.branch !== state.implementation.branch
      ) {
        throw new Error(
          "Verification must run at the reviewed commit on the issue branch",
        );
      }
      if (
        JSON.stringify(checkSpecs(verification.checks)) !==
          JSON.stringify(checkSpecs(plan.checks))
      ) {
        throw new Error(
          "Verification must run every plan check exactly as approved, in order",
        );
      }
      const baseline = verification.baseline ?? [];
      if (new Set(baseline.map((b) => b.id)).size !== baseline.length) {
        throw new Error("Baseline check IDs must be unique");
      }
      const runs = [...verification.checks, ...baseline];
      const consistent = runs.every((result) =>
        (result.status === "passed") ===
          (result.exitCode === 0 && result.worktreeUnchanged)
      ) &&
        (verification.status === "passed") ===
          (runs.every((result) => result.status === "passed") &&
            verification.rebaseProbe?.status !== "conflicts");
      if (!consistent) {
        throw new Error(
          "Verification status must follow its recorded exit codes and worktree checks",
        );
      }
      state.verification = verification;
      break;
    }
    case "ready": {
      requirePhase(state, ["implementing"]);
      const ready = ActionSchemas.ready.parse(args);
      const plan = requirePlan(state);
      if (
        !state.codeReview || state.codeReview.planVersion !== plan.version ||
        reviewedHead(state) !== ready.commit ||
        state.implementation?.head !== ready.commit ||
        state.approval?.planVersion !== plan.version
      ) {
        throw new Error(
          "Merge authorization must match the reviewed commit and approved plan",
        );
      }
      requireCurrentReviews(state, ready.commit);
      if (activeReviewFix(state)) {
        throw new Error(
          "Finish or roll back selected review repairs before merge",
        );
      }
      const outstanding = outstandingReviewFindings(state);
      if (outstanding.length) {
        state.reviewDecisions = [...(state.reviewDecisions ?? []), {
          id: crypto.randomUUID(),
          reviewFingerprint: codeReviewFingerprint(state),
          request: ready.mergeRequest,
          repair: [],
          ignore: outstanding.map(({ role, findingId }) => ({
            role,
            findingId,
          })),
          planVersion: plan.version,
          commit: ready.commit,
          codeReview: state.codeReview!,
          uxReview: state.uxReview!,
          generation: planningGeneration(state),
          ...(state.rollbackId ? { rollbackId: state.rollbackId } : {}),
        }];
      }
      const gate = implementationMergeGate(state);
      if (gate.kind === "legacy" && gate.failedPreliminary) {
        throw new Error(
          "Resolve failed preliminary checks before requesting a merge",
        );
      }
      if (gate.kind === "unverified") {
        throw new Error(
          "Run verify for the reviewed commit before requesting a merge",
        );
      }
      if (gate.kind === "failed") {
        throw new Error(
          `Verification failed for ${
            failedCheckIds(gate.verification).join(", ")
          }; repair and verify a new reviewed commit, or rerun verify`,
        );
      }
      state.mergeAuthorization = {
        commit: ready.commit,
        planVersion: plan.version,
        request: ready.mergeRequest,
      };
      state.phase = "ready";
      break;
    }
    case "begin_merge": {
      requirePhase(state, ["ready"]);
      const { attempt } = ActionSchemas.begin_merge.parse(args);
      if (
        !state.mergeAuthorization ||
        attempt.originalHead !== state.mergeAuthorization.commit ||
        attempt.bootstrapPin !== state.verification?.bootstrap?.pin ||
        (attempt.bootstrapPin !== undefined &&
          attempt.skipCiRequest !== state.verification?.bootstrap?.waiver)
      ) {
        throw new Error("Merge attempt does not match the authorized commit");
      }
      requireCurrentReviews(state, attempt.originalHead);
      requireReviewAcceptance(state);
      focusedMergeInput(state, attempt);
      state.attempt = attempt;
      delete state.lastFailure;
      break;
    }
    case "repair": {
      requirePhase(state, ["implementing", "ready"]);
      const { reason } = ActionSchemas.repair.parse(args);
      const failure = activeMergeFailure(state);
      const gate = !failure && state.phase === "implementing" &&
          state.codeReview && state.plan
        ? implementationMergeGate(state)
        : undefined;
      // The implement agent sees lastFailure; copy the recorded evidence there.
      const evidence = failure
        ? describeMergeFailure(failure)
        : gate?.kind === "failed"
        ? describeVerificationFailure(gate.verification)
        : undefined;
      if (!reason && !evidence) {
        throw new Error(
          "repair needs a reason unless a failed verification or merge attempt is recorded",
        );
      }
      const failedCommit = failure?.ciStatus === "failed"
        ? failure.originalCommit
        : gate?.kind === "failed" &&
            gate.verification.rebaseProbe?.status !== "conflicts"
        ? gate.verification.commit
        : undefined;
      const source = failedCommit ??
        (!evidence && !state.attempt ? reviewedHead(state) : undefined);
      const pair = source && reviewedHead(state) === source &&
          state.uxReview && canReplayReviews(state)
        ? {
          replayOnly: !failedCommit,
          review_code: implementationReviewFingerprint(state, "review_code"),
          review_ux: implementationReviewFingerprint(state, "review_ux"),
          ...(state.reviewReplay ? { reviewReplay: state.reviewReplay } : {}),
        }
        : undefined;
      clearReview(state);
      if (pair) state.repairReviewBase = pair;
      state.phase = "implementing";
      state.lastFailure = [reason, evidence].filter(Boolean).join("\n\n");
      break;
    }
    case "merged": {
      requirePhase(state, ["ready"]);
      const { receipt } = ActionSchemas.merged.parse(args);
      if (
        !state.attempt || receipt.attemptId !== state.attempt.id ||
        receipt.originalCommit !== state.attempt.originalHead ||
        receipt.originalCommit !== state.mergeAuthorization?.commit ||
        receipt.worktree !== state.implementation?.worktree ||
        receipt.bootstrapPin !== state.attempt.bootstrapPin ||
        receipt.branch !== state.implementation?.branch
      ) {
        throw new Error(
          "Merge receipt must match the active authorized attempt and implementation",
        );
      }
      if (receipt.mergedCommit !== receipt.rebasedCommit) {
        throw new Error("Merged commit must be the verified rebased commit");
      }
      const focused = focusedMergeInput(state, state.attempt);
      const gate = receipt.focusedGate;
      if (
        Boolean(gate) !== Boolean(focused) ||
        (gate && (receipt.ciStatus !== "passed" ||
          gate.verificationId !== focused?.verificationId ||
          gate.request !== focused.request ||
          JSON.stringify(gate.checks) !== JSON.stringify(focused.checks)))
      ) {
        throw new Error(
          "Focused merge receipt must match the attempt's approved verification",
        );
      }
      if (
        receipt.ciStatus === "skipped" &&
        (!state.attempt.skipCiRequest ||
          receipt.skipCiRequest !== state.attempt.skipCiRequest)
      ) {
        throw new Error(
          "Skipped CI requires the explicit request recorded on this attempt",
        );
      }
      if (receipt.ciStatus === "passed" && receipt.skipCiRequest) {
        throw new Error(
          "Passed CI receipts cannot also claim a CI skip request",
        );
      }
      state.receipt = receipt;
      state.phase = "merged";
      delete state.attempt;
      delete state.lastFailure;
      break;
    }
    case "done": {
      requirePhase(state, ["merged"]);
      if (!state.receipt) {
        throw new Error("Completion requires a verified local merge receipt");
      }
      state.outcome = ActionSchemas.done.parse(args);
      delete state.outcomeRollback;
      state.phase = "done";
      break;
    }
    default:
      throw new Error(`Unknown lifecycle action: ${action}`);
  }
  return StateSchema.parse(state);
}

export async function digestIssue(
  issue: Pick<Issue, "workspace" | "itemId" | "text" | "note">,
): Promise<string> {
  // Stable lexicographic keys; excludes mutable classifications and completion state.
  const value = JSON.stringify({
    id: issue.itemId,
    note: issue.note,
    text: issue.text,
    workspace: issue.workspace,
  });
  const hash = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(value),
  );
  return Array.from(
    new Uint8Array(hash),
    (byte) => byte.toString(16).padStart(2, "0"),
  ).join("");
}

export type AgendaCommand = (
  args: string[],
  signal?: AbortSignal,
) => Promise<unknown>;

class AgendaCommandError extends Error {
  constructor(code: number, readonly stderr: string) {
    super(`Agenda exited ${code}: ${stderr}`);
  }

  /** Another process had the store open, so Agenda read and changed nothing. */
  get locked(): boolean {
    return this.stderr.includes("Cannot lock document");
  }

  missingItem(id: number): boolean {
    try {
      const { error } = JSON.parse(this.stderr);
      return error.code === "operation_failed" &&
        error.message === `Item ${id} does not exist`;
    } catch {
      return false;
    }
  }
}

/** Run Agenda. It never waits for its own lock, so retry while it is busy. */
export async function agendaCommand(
  args: string[],
  signal?: AbortSignal,
): Promise<unknown> {
  const deadline = Date.now() + 10_000;
  while (true) {
    try {
      return await runAgenda(args, signal);
    } catch (error) {
      if (
        !(error instanceof AgendaCommandError && error.locked) ||
        Date.now() >= deadline
      ) throw error;
    }
    // An abort ends the wait early. The next run reports it.
    await sleep(50, undefined, { signal }).catch(() => {});
  }
}

async function runAgenda(
  args: string[],
  signal?: AbortSignal,
): Promise<unknown> {
  signal?.throwIfAborted();
  const child = new Deno.Command("agenda", {
    args,
    // A wrapper may exit while its descendants still hold the output pipes.
    detached: signal !== undefined,
    stdin: "null",
    stdout: "piped",
    stderr: "piped",
  }).spawn();
  const stop = () => {
    try {
      Deno.kill(-child.pid, "SIGKILL");
    } catch (error) {
      if (!(error instanceof Deno.errors.NotFound)) throw error;
    }
  };
  signal?.addEventListener("abort", stop, { once: true });
  const result = await child.output().finally(() =>
    signal?.removeEventListener("abort", stop)
  );
  signal?.throwIfAborted();
  const decode = new TextDecoder();
  if (!result.success) {
    throw new AgendaCommandError(
      result.code,
      decode.decode(result.stderr).trim(),
    );
  }
  try {
    return JSON.parse(decode.decode(result.stdout));
  } catch (cause) {
    throw new Error("Agenda returned invalid JSON", { cause });
  }
}

const AssignmentSchema = z.object({
  value: z.union([z.literal("standard"), z.object({}).loose()]),
});
const DateAssignmentSchema = z.object({ recurrence: z.unknown() });
const AgendaItemSchema = z.object({
  id: z.number().int().positive().safe(),
  kind: z.enum(["task", "note"]),
  text: z.string().min(1),
  note: z.string(),
  status: z.enum(["pending", "in-progress", "waiting", "done", "cancelled"])
    .nullable(),
  completed: z.boolean(),
  blocked: z.boolean(),
  discarded_at: z.number().int().nullable(),
  assignments: z.array(AssignmentSchema),
});
const AgendaEnvelopeSchema = z.object({
  item: AgendaItemSchema,
});

async function agendaRecord(
  workspace: string,
  itemId: number,
  command: AgendaCommand,
) {
  Workspace.parse(workspace);
  z.number().int().positive().safe().parse(itemId);
  const envelope = AgendaEnvelopeSchema.parse(
    await command([
      "--workspace",
      workspace,
      "--json",
      "item",
      "show",
      String(itemId),
    ]),
  );
  if (envelope.item.id !== itemId) {
    throw new Error("Agenda returned a different item ID");
  }
  return envelope.item;
}

function validateAgendaItem(
  item: z.infer<typeof AgendaItemSchema>,
  allowCompleted: boolean,
): void {
  if (item.kind !== "task") {
    throw new Error("Agenda issues must be tasks, not reference notes");
  }
  if (item.status === null || item.completed !== (item.status === "done")) {
    throw new Error("Agenda task status does not match its completion state");
  }
  if (item.status === "cancelled") {
    throw new Error("Agenda issue is cancelled; reopen it before continuing");
  }
  if (item.discarded_at !== null) throw new Error("Agenda issue is trashed");
  if (item.completed && !allowCompleted) {
    throw new Error("Agenda issue is already completed");
  }
  for (const { value } of item.assignments) {
    if (value === "standard") continue;
    if (Object.hasOwn(value, "date")) {
      const { recurrence } = DateAssignmentSchema.parse(value.date);
      if (recurrence !== null) {
        throw new Error("Recurring Agenda tasks cannot be development issues");
      }
    } else if (
      !Object.hasOwn(value, "text") && !Object.hasOwn(value, "number")
    ) {
      throw new Error("Agenda returned an invalid assignment value");
    }
  }
}

export type AgendaWorkStatus = "in-progress" | "waiting";

/** Update an open task and verify Agenda's single-item mutation receipt. */
export async function setAgendaWorkStatus(
  workspace: string,
  itemId: number,
  requested: AgendaWorkStatus,
  command: AgendaCommand = agendaCommand,
  { respectBlockers = false } = {},
) {
  const item = await agendaRecord(workspace, itemId, command);
  const status = respectBlockers && item.blocked ? "waiting" : requested;
  if (
    item.kind !== "task" || item.discarded_at !== null || item.completed ||
    item.status === "cancelled" || item.status === status
  ) return;
  // A claimed issue may acquire a dependency while work is in progress.
  // Its blocked flag is independent of the controller's work status.
  validateAgendaItem(item, false);
  const receipt = z.object({ items: z.tuple([AgendaItemSchema]) }).parse(
    await command([
      "--workspace",
      workspace,
      "--json",
      "item",
      "status",
      status,
      String(itemId),
    ]),
  );
  const [updated] = receipt.items;
  if (
    updated.id !== itemId || updated.status !== status || updated.completed ||
    updated.kind !== "task" || updated.discarded_at !== null
  ) {
    throw new Error("Agenda did not confirm the requested task status");
  }
}

async function blockingRelationships(
  workspace: string,
  itemId: number,
  command: AgendaCommand,
) {
  const deadline = AbortSignal.timeout(2000);
  const groups: string[] = [];
  for (const relation of ["prerequisites", "children"]) {
    if (deadline.aborted) break;
    try {
      const { items } = z.object({ items: z.array(AgendaItemSchema) }).parse(
        await command([
          "--workspace",
          workspace,
          "--json",
          "item",
          "list",
          "--kind",
          "task",
          "--related",
          `${relation}:${itemId}`,
        ], deadline),
      );
      const blockers = items.filter((item) =>
        !item.completed && item.discarded_at === null &&
        (relation === "prerequisites" || item.status !== "cancelled")
      );
      if (blockers.length) {
        groups.push(
          `${relation}: ${
            blockers.map((item) => `#${item.id} ${item.text} (${item.status})`)
              .join(", ")
          }`,
        );
      }
    } catch {
      // Relationship details are advisory. The original blocked flag is authoritative.
    }
  }
  return groups.join("; ");
}

async function eligibleAgendaRecord(
  workspace: string,
  itemId: number,
  allowCompleted: boolean,
  command: AgendaCommand,
) {
  const item = await agendaRecord(workspace, itemId, command);
  validateAgendaItem(item, allowCompleted);
  if (item.blocked) {
    const details = await blockingRelationships(workspace, itemId, command);
    throw new Error(
      details
        ? `Agenda issue is blocked by ${details}`
        : "Agenda issue is blocked by unfinished prerequisites or open child tasks",
    );
  }
  return item;
}

export async function readAgenda(
  workspace: string,
  itemId: number,
  allowCompleted = false,
  command: AgendaCommand = agendaCommand,
): Promise<Issue> {
  const item = await eligibleAgendaRecord(
    workspace,
    itemId,
    allowCompleted,
    command,
  );
  const issue = { workspace, itemId, text: item.text, note: item.note };
  return IssueSchema.parse({ ...issue, digest: await digestIssue(issue) });
}

/** Rollback reopens a completed task without changing its requirements. Safe to retry. */
export async function reopenAgenda(
  issue: Issue,
  command: AgendaCommand = agendaCommand,
): Promise<void> {
  const item = await eligibleAgendaRecord(
    issue.workspace,
    issue.itemId,
    true,
    command,
  );
  const digest = await digestIssue({
    ...issue,
    text: item.text,
    note: item.note,
  });
  if (digest !== issue.digest) {
    throw new Error(
      "Agenda description changed during rollback; inspect the recovery record",
    );
  }
  if (item.completed) {
    await command([
      "--workspace",
      issue.workspace,
      "--json",
      "item",
      "reopen",
      String(issue.itemId),
    ]);
  }
  const after = await readAgenda(issue.workspace, issue.itemId, false, command);
  if (after.digest !== issue.digest) {
    throw new Error(
      "Agenda description changed during rollback; inspect the recovery record",
    );
  }
}

/** Marker in a follow-up item's note; summarize retries find the item by it. */
export function followUpMarker(followUp: ReviewFollowUp): string {
  return `yinz-follow-up-${
    createHash("sha256").update(identityKey(followUp.finding)).digest("hex")
      .slice(0, 24)
  }`;
}

/** Title and note of a follow-up's separate Agenda item. */
export function followUpItem(
  issue: Issue,
  followUp: ReviewFollowUp,
  marker: string,
) {
  const review = followUp.finding.role === "review_code" ? "code" : "UX";
  const detail = followUp.detail;
  return {
    // Kept free of finding prose: Agenda reads dates from item titles.
    title: `Follow-up from #${issue.itemId}: ${review} review ${detail.id}`,
    note: [
      detail.description,
      `Severity: ${detail.severity} (deferred by the issue lifecycle; not repaired before merge).`,
      `Issue: ${issue.workspace}/${issue.itemId}: ${issue.text}`,
      `Reviewed commit: ${followUp.commit}`,
      ...(detail.affectedPaths?.length
        ? [`Affected paths: ${detail.affectedPaths.join(", ")}`]
        : []),
      ...(detail.evidence?.length
        ? [`Evidence: ${detail.evidence.join("; ")}`]
        : []),
      `Marker: ${marker}`,
    ].join("\n"),
  };
}

/**
 * The Agenda item for a follow-up: one an earlier attempt already created
 * (found by its marker), else a new one. Never edits the issue's own item.
 */
export async function fileFollowUpItem(
  issue: Issue,
  followUp: ReviewFollowUp,
  marker: string,
  command: AgendaCommand = agendaCommand,
): Promise<number> {
  const Listed = z.object({
    items: z.array(
      z.object({ id: z.number().int().positive().safe(), note: z.string() })
        .loose(),
    ),
  }).loose();
  const listed = Listed.parse(
    await command([
      "--workspace",
      issue.workspace,
      "--json",
      "item",
      "list",
      "--search",
      marker,
      "--status",
      "all",
    ]),
  );
  const existing = listed.items.find((item) =>
    item.id !== issue.itemId && item.note.includes(marker)
  );
  if (existing) return existing.id;
  const { title, note } = followUpItem(issue, followUp, marker);
  const added = z.object({
    item: z.object({
      id: z.number().int().positive().safe(),
      note: z.string(),
    }).loose(),
  }).loose().parse(
    await command([
      "--workspace",
      issue.workspace,
      "--json",
      "item",
      "add",
      title,
      "--note",
      note,
    ]),
  );
  if (added.item.id === issue.itemId || !added.item.note.includes(marker)) {
    throw new Error("Agenda did not confirm the follow-up item");
  }
  return added.item.id;
}

/** A deferred finding is related work, independent of issue completion. */
export async function linkFollowUpItem(
  issue: Issue,
  itemId: number,
  command: AgendaCommand = agendaCommand,
) {
  const args = ["--workspace", issue.workspace, "--json", "link"];
  const related = (raw: unknown) =>
    z.object({
      links: z.array(
        z.object({ source: z.number(), target: z.number(), kind: z.string() }),
      ),
    }).parse(raw).links.some((link) =>
      link.kind === "related" &&
      ((link.source === issue.itemId && link.target === itemId) ||
        (link.source === itemId && link.target === issue.itemId))
    );
  if (
    related(
      await command([
        ...args,
        "list",
        "--item",
        String(itemId),
        "--kind",
        "related",
      ]),
    )
  ) return;
  if (
    !related(
      await command([
        ...args,
        "add",
        String(issue.itemId),
        String(itemId),
        "--kind",
        "related",
      ]),
    )
  ) {
    throw new Error("Agenda did not confirm the follow-up link");
  }
}

/** Only an explicit missing-item response permits replacing a saved follow-up. */
export async function missingFollowUp(
  workspace: string,
  itemId: number,
): Promise<boolean> {
  try {
    await agendaRecord(workspace, itemId, agendaCommand);
    return false;
  } catch (error) {
    if (error instanceof AgendaCommandError && error.missingItem(itemId)) {
      return true;
    }
    throw error;
  }
}

export async function checkCompletionIssue(issue: Issue, read = readAgenda) {
  const expected = IssueSchema.parse(issue);
  const current = await read(expected.workspace, expected.itemId, true);
  if (current.digest !== expected.digest) {
    throw new Error("Agenda description changed before completion");
  }
  return expected;
}

/** Complete only the captured issue; retries preserve its description and verify the result. */
export async function completeAgenda(
  issue: Issue,
  command: AgendaCommand = agendaCommand,
): Promise<Issue> {
  const expected = await checkCompletionIssue(
    issue,
    (workspace, id, allowCompleted) =>
      readAgenda(workspace, id, allowCompleted, command),
  );
  const completion = z.object({
    items: z.tuple([z.object({
      id: AgendaItemSchema.shape.id,
      status: z.literal("done"),
      completed: z.literal(true),
    })]),
    completion: z.object({
      created: z.literal(0).optional(),
      created_items: z.array(z.unknown()).length(0),
    }),
  }).parse(
    await command([
      "--workspace",
      expected.workspace,
      "--json",
      "item",
      "done",
      String(expected.itemId),
    ]),
  );
  if (completion.items[0].id !== expected.itemId) {
    throw new Error("Agenda did not confirm issue completion");
  }
  const after = await eligibleAgendaRecord(
    expected.workspace,
    expected.itemId,
    true,
    command,
  );
  if (!after.completed) {
    throw new Error("Agenda issue is still pending after completion");
  }
  const result = {
    workspace: expected.workspace,
    itemId: expected.itemId,
    text: after.text,
    note: after.note,
  };
  const digest = await digestIssue(result);
  if (digest !== expected.digest) {
    throw new Error(
      "Agenda description changed during completion; inspect the item",
    );
  }
  return IssueSchema.parse({ ...result, digest });
}
