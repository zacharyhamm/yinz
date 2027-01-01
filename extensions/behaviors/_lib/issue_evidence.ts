/** The submission protocol shared by lifecycle controllers and Swamp workers. */
import { createHash } from "node:crypto";
import { z } from "npm:zod@4.6.7";
import {
  ActionSchemas,
  activeReviewFix,
  adoptedPlan,
  blockingPlanFindings,
  CorrectnessReviewSchema,
  decisionReview,
  DetailedPlanSchema,
  DraftSchema,
  FindingsSchema,
  implementationReviewFingerprint,
  initialPlanning,
  planningGeneration,
  PlanReviewSchema,
  previousPlanFindings,
  priorFindingObligations,
  priorImplementationFindings,
  recordFeedback,
  RepairResultSchema,
  repositoryPath,
  reviewScope,
  ReviewWithRevisionSchema,
  RevisionPlanSchema,
  selectedRepairFindings,
  StateSchema,
  transition,
  validateFindingEvidence,
  validateImplementationReview,
  validatePlanReview,
  validateRepairMappings,
  validateRepairResponses,
  validateRepairResult,
} from "./lifecycle.ts";
import {
  ContinuityContext,
  isInlineBaseline,
  LegacyGitBaseline,
  RoundRecord,
  validateAdvisory,
} from "./review_continuity.ts";
import { AgentConfigSchema } from "./yinz_agent.ts";
import type { AssignmentFiles } from "./assignment_files.ts";
import { canonical, evidenceDigest } from "./canonical.ts";

const Digest = z.string().regex(/^[0-9a-f]{64}$/);
const Commit = z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/);
export const RoleSchema = z.enum([
  "triage",
  "plan",
  "review_plan",
  "implement",
  "review_code",
  "review_ux",
  "plan_review_fixes",
  "implement_review_fixes",
]);
export const ImplementationResult = z.object({
  summary: z.string().trim().min(1),
  commit: Commit,
}).strict();
export const RoleSchemas = {
  triage: ActionSchemas.triage,
  plan: ActionSchemas.plan,
  review_plan: ActionSchemas.review_plan,
  implement: ImplementationResult,
  review_code: ActionSchemas.review_code,
  review_ux: ActionSchemas.review_ux,
  plan_review_fixes: ActionSchemas.plan_review_fixes,
  implement_review_fixes: RepairResultSchema,
};
export const RoleEvidenceSchema = z.discriminatedUnion("role", [
  z.object({ role: z.literal("triage"), evidence: RoleSchemas.triage })
    .strict(),
  z.object({ role: z.literal("plan"), evidence: RoleSchemas.plan }).strict(),
  z.object({
    role: z.literal("review_plan"),
    evidence: RoleSchemas.review_plan,
  })
    .strict(),
  z.object({ role: z.literal("implement"), evidence: RoleSchemas.implement })
    .strict(),
  z.object({
    role: z.literal("review_code"),
    evidence: RoleSchemas.review_code,
  })
    .strict(),
  z.object({ role: z.literal("review_ux"), evidence: RoleSchemas.review_ux })
    .strict(),
  z.object({
    role: z.literal("plan_review_fixes"),
    evidence: RoleSchemas.plan_review_fixes,
  }).strict(),
  z.object({
    role: z.literal("implement_review_fixes"),
    evidence: RoleSchemas.implement_review_fixes,
  }).strict(),
]);
export type RoleEvidence = z.infer<typeof RoleEvidenceSchema>;
/**
 * Submission input. Review roles may omit the plan version and reviewed commit:
 * the bound assignment determines them, and fillAssignedEvidence supplies them
 * before the strict RoleEvidenceSchema parse. Receipts keep requiring both.
 */
export const SubmitRoleSchemas = {
  ...RoleSchemas,
  review_plan: ActionSchemas.review_plan.partial({ planVersion: true }),
  review_code: ActionSchemas.review_code.partial({
    planVersion: true,
    commit: true,
  }),
  review_ux: ActionSchemas.review_ux.partial({
    planVersion: true,
    commit: true,
  }),
};
export const SubmitRoleEvidenceSchema = z.discriminatedUnion("role", [
  z.object({ role: z.literal("triage"), evidence: SubmitRoleSchemas.triage })
    .strict(),
  z.object({ role: z.literal("plan"), evidence: SubmitRoleSchemas.plan })
    .strict(),
  z.object({
    role: z.literal("review_plan"),
    evidence: SubmitRoleSchemas.review_plan,
  }).strict(),
  z.object({
    role: z.literal("implement"),
    evidence: SubmitRoleSchemas.implement,
  }).strict(),
  z.object({
    role: z.literal("review_code"),
    evidence: SubmitRoleSchemas.review_code,
  }).strict(),
  z.object({
    role: z.literal("review_ux"),
    evidence: SubmitRoleSchemas.review_ux,
  }).strict(),
  z.object({
    role: z.literal("plan_review_fixes"),
    evidence: SubmitRoleSchemas.plan_review_fixes,
  }).strict(),
  z.object({
    role: z.literal("implement_review_fixes"),
    evidence: SubmitRoleSchemas.implement_review_fixes,
  }).strict(),
]);
const Envelope = { taskId: z.uuid(), assignmentDigest: Digest };
export const SubmitArgsSchema = z.discriminatedUnion("role", [
  SubmitRoleEvidenceSchema.options[0].extend(Envelope),
  SubmitRoleEvidenceSchema.options[1].extend(Envelope),
  SubmitRoleEvidenceSchema.options[2].extend(Envelope),
  SubmitRoleEvidenceSchema.options[3].extend(Envelope),
  SubmitRoleEvidenceSchema.options[4].extend(Envelope),
  SubmitRoleEvidenceSchema.options[5].extend(Envelope),
  SubmitRoleEvidenceSchema.options[6].extend(Envelope),
  SubmitRoleEvidenceSchema.options[7].extend(Envelope),
]);
export const EvidenceTargetSchema = z.object({
  protocol: z.literal(1),
  behaviorName: z.string().regex(/^issue-evidence-[0-9a-f-]{36}$/),
  controlDir: z.string().min(1),
  assignmentDigest: Digest,
}).strict();
const AssignmentCoreSchema = z.object({
  protocol: z.literal(1),
  controlDir: z.string().min(1),
  parentId: z.string().min(1),
  parentName: z.string().min(1),
  taskId: z.uuid(),
  agentBehavior: z.string().min(1),
  role: RoleSchema,
  config: AgentConfigSchema,
  before: StateSchema,
  generation: z.string().min(1),
  request: z.string().min(1).optional(),
  reviewCommit: Commit.optional(),
  // 3 is contract 2 plus private assignment files; the digest core is the same.
  contractVersion: z.literal([2, 3]).optional(),
  evidencePolicy: z.literal(["medium-defects", "brief-plan", "bounded-review"])
    .optional(),
  continuity: ContinuityContext.optional(),
  round: RoundRecord.optional(),
}).strict();
export const AssignmentSchema = AssignmentCoreSchema.extend({
  digest: Digest,
  promptDigest: Digest,
});
export type Assignment = z.infer<typeof AssignmentSchema>;
export const EvidenceReceiptSchema = z.object({
  taskId: z.uuid(),
  assignmentDigest: Digest,
  payloadDigest: Digest,
  acceptedAt: z.iso.datetime(),
  payload: RoleEvidenceSchema,
  next: StateSchema,
}).strict();
export type EvidenceReceipt = z.infer<typeof EvidenceReceiptSchema>;
export const SubmissionSchema = z.discriminatedUnion("status", [
  z.object({ status: z.literal("open"), assignment: AssignmentSchema })
    .strict(),
  z.object({
    status: z.literal("accepted"),
    assignment: AssignmentSchema,
    receipt: EvidenceReceiptSchema,
  }).strict(),
  z.object({
    status: z.literal("superseded"),
    assignment: AssignmentSchema,
    operationId: z.uuid(),
    receipt: EvidenceReceiptSchema.optional(),
  }).strict(),
]);

export { canonical, evidenceDigest } from "./canonical.ts";
/** Contracts 2 and 3 bind review continuity; 3 also delivers assignment files. */
export const hasContinuityContract = (version?: number) =>
  version === 2 || version === 3;

/** A UX review dispatched with the technical review, before its result exists. */
export function besideTechnical(
  task: { role: string; before: { codeReview?: unknown } },
) {
  return task.role === "review_ux" && !task.before.codeReview;
}

export type AssignmentTask = {
  id: string;
  behaviorName: string;
  role: z.infer<typeof RoleSchema>;
  config: z.infer<typeof AgentConfigSchema>;
  before: z.infer<typeof StateSchema>;
  request?: string;
  reviewCommit?: string;
  contractVersion?: 2 | 3;
  evidencePolicy?: Assignment["evidencePolicy"];
  continuity?: z.infer<typeof ContinuityContext>;
  round?: z.infer<typeof RoundRecord>;
};

/** Saved assignments must regenerate their original schema byte for byte. */
export function assignmentEvidenceSchema(
  task: Pick<AssignmentTask, "role" | "before" | "evidencePolicy">,
  fillVersion: boolean,
) {
  if (task.role === "plan") {
    if (task.evidencePolicy === "brief-plan") return DraftSchema;
    return initialPlanning(task.before)
      ? DetailedPlanSchema
      : RevisionPlanSchema;
  }
  if (task.role === "review_plan") {
    if (task.evidencePolicy === "brief-plan") {
      return fillVersion
        ? CorrectnessReviewSchema.partial({ planVersion: true })
        : CorrectnessReviewSchema;
    }
    const schema = task.before.plan?.constraints
      ? ReviewWithRevisionSchema
      : PlanReviewSchema;
    return fillVersion ? schema.partial({ planVersion: true }) : schema;
  }
  if (
    (task.role === "review_code" || task.role === "review_ux") &&
    task.evidencePolicy !== "bounded-review"
  ) {
    // The schema file is hashed into an existing worker's manifest.
    const schema = fillVersion
      ? SubmitRoleSchemas[task.role]
      : RoleSchemas[task.role];
    return schema.extend({
      findings: FindingsSchema,
      baseline: LegacyGitBaseline.optional(),
    });
  }
  return fillVersion ? SubmitRoleSchemas[task.role] : RoleSchemas[task.role];
}
export function assignmentCore(
  parent: { modelId: string; definition: { name: string } },
  task: AssignmentTask,
  controlDir: string,
) {
  return AssignmentCoreSchema.parse({
    protocol: 1,
    controlDir,
    parentId: parent.modelId,
    parentName: parent.definition.name,
    taskId: task.id,
    agentBehavior: task.behaviorName,
    role: task.role,
    config: task.config,
    before: task.before,
    generation: planningGeneration(task.before),
    request: task.request,
    reviewCommit: task.reviewCommit,
    contractVersion: task.contractVersion,
    evidencePolicy: task.evidencePolicy,
    continuity: task.continuity,
    round: task.round,
  });
}
/** Complete obligations; repeated historical diffs have exact saved-snapshot references. */
export function reviewPacket(state: z.infer<typeof StateSchema>) {
  let referenced = false;
  const review = (
    value: NonNullable<typeof state.codeReview | typeof state.uxReview>,
    source: string,
  ) => {
    const baseline = value.baseline;
    // Referenced diffs are already small; inline bodies become snapshot refs.
    if (baseline && !isInlineBaseline(baseline)) referenced = true;
    return {
      ...value,
      sourceRef: `assignment.before.${source}`,
      ...(baseline && isInlineBaseline(baseline)
        ? {
          baseline: {
            ...baseline,
            featureDiff: {
              sourceRef: `assignment.before.${source}.baseline.featureDiff`,
            },
            ...(baseline.delta !== undefined
              ? {
                delta: {
                  sourceRef: `assignment.before.${source}.baseline.delta`,
                },
              }
              : {}),
          },
        }
        : {}),
    };
  };
  const decisions = (state.reviewDecisions ?? []).map((decision, index) => ({
    ...decision,
    sourceRef: `assignment.before.reviewDecisions[${index}]`,
    codeReview: review(
      decision.codeReview,
      `reviewDecisions[${index}].codeReview`,
    ),
    ...(decision.uxReview
      ? {
        uxReview: review(
          decision.uxReview,
          `reviewDecisions[${index}].uxReview`,
        ),
      }
      : {}),
  }));
  const fix = activeReviewFix(state);
  const adoption = adoptedPlan(state);
  return {
    requirements: state.issue,
    currentPlan: state.plan,
    approvedPlan: state.approval?.planVersion === state.plan?.version
      ? state.plan
      : undefined,
    planReview: state.planReview,
    planApproval: state.approval,
    // Conditional, so packets saved without an adoption keep their digests. A
    // replaced or since reviewed plan did not skip the stages it records.
    ...(adoption ? { adoption } : {}),
    planningContext: state.planningContext,
    workerProposedAcceptedDecisions: state.planningContext?.acceptedDecisions ??
      [],
    controllerAdjudications: state.planningContext?.adjudications ?? [],
    userReviewAuthorizations: decisions,
    selectedFindings: selectedRepairFindings(state),
    priorFindings: priorImplementationFindings(state),
    currentReviews: {
      technical: state.codeReview
        ? review(state.codeReview, "codeReview")
        : undefined,
      ux: state.uxReview ? review(state.uxReview, "uxReview") : undefined,
    },
    reviewArchives: (state.reviewHistory ?? []).map((entry, index) => ({
      ...entry,
      review: review(entry.review, `reviewHistory[${index}].review`),
    })),
    approvedRepair: fix ? decisions.find((d) => d.id === fix.id) : undefined,
    verification: state.verification,
    mergeFailures: state.mergeFailures ?? [],
    lastFailure: state.lastFailure,
    limitations: [
      "Historical records are context, never current approval. Saved-snapshot sourceRef paths are retrievable from the assigned submission's content.assignment.before via its authorized data query. Historical diffs are referenced without truncation; the current baseline includes the complete feature diff. Failure log references retain complete output where summary lists are bounded.",
      // Appended only for referenced baselines, so packets of assignments
      // saved before diffs moved out of line keep their bound digests.
      ...(referenced
        ? [
          "A baseline's featureDiffRef/deltaRef names a diff stored once by content: its sha256 and byte length describe the decoded diff, readable as the issue behavior's review-diff-<sha256> data. Your current baseline's diffs are delivered as assignment files.",
        ]
        : []),
    ],
  };
}
/** Only marked re-reviews use the compact form. Unmarked packet bytes are immutable. */
export function assignmentPacket(
  state: z.infer<typeof StateSchema>,
  role: z.infer<typeof RoleSchema>,
  { packetFormat, scope, baseline }: Pick<
    z.infer<typeof ContinuityContext>,
    "packetFormat" | "scope" | "baseline"
  >,
) {
  if (!packetFormat) return reviewPacket(state);
  // A failed check is repaired by an implementer, independently of any
  // earlier review selection. Never attribute an old response to that diff.
  const gate = state.repairReviewBase;
  const fix = gate ? undefined : state.reviewDecisions?.at(-1);
  const plan = state.plan;
  if (
    (role !== "review_code" && role !== "review_ux") ||
    scope?.kind !== "delta" ||
    !plan || !baseline || !(gate?.result || fix?.result)
  ) throw new Error("Invalid delta packet assignment");
  const priorFindings = priorFindingObligations(state, role);
  const ids = new Set(priorFindings.map((p) => p.ref.findingId));
  const responses = fix?.result?.responses ?? [];
  const paths = new Set(
    [
      ...scope.paths,
      ...priorFindings.flatMap((p) => p.finding.affectedPaths ?? []),
      ...responses.flatMap((r) => r.affectedPaths),
    ].map(repositoryPath),
  );
  const checkIds = new Set([
    ...priorFindings.flatMap((p) => p.finding.checkIds ?? []),
    ...responses.flatMap((r) => r.checkIds),
  ]);
  const checks = [
    ...(plan.checks ?? []),
    ...(state.reviewDecisions ?? []).flatMap((d) =>
      d.planVersion === plan.version && d.result
        ? [
          ...(d.approval ? d.plan?.checks ?? [] : []),
          ...(d.result.checks ?? []),
        ]
        : []
    ),
  ];
  const covered = new Set(
    checks.filter((c) => checkIds.has(c.id)).flatMap((c) => c.covers),
  );
  // Brief plans have no file inventory. Keep their short step list intact.
  const steps = plan.steps.filter((s) =>
    !s.files || covered.has(s.id) ||
    s.files.some((f) => paths.has(repositoryPath(f)))
  );
  const dispositions = (state.reviewDecisions ?? []).flatMap((d, index) => {
    if (
      d.generation !== planningGeneration(state) ||
      d.rollbackId !== state.rollbackId ||
      d.planVersion !== plan.version
    ) return [];
    const relevant = (r: typeof d.repair[number]) =>
      r.role === role && ids.has(r.findingId);
    const repair = d.repair.filter(relevant);
    const ignore = d.ignore.filter(relevant);
    return repair.length || ignore.length
      ? [{
        sourceRef: `assignment.before.reviewDecisions[${index}]`,
        commit: decisionReview(d, role)?.commit,
        request: d.request,
        repair,
        ignore,
      }]
      : [];
  });
  return {
    requirements: state.issue,
    approvedPlan: {
      version: plan.version,
      summary: plan.summary,
      ...(plan.constraints ? { constraints: plan.constraints } : {}),
      steps,
    },
    checks: checks.filter((c) =>
      checkIds.has(c.id) || c.covers.some((id) =>
        steps.some((s) => s.id === id)
      ) || fix?.result?.checks?.includes(c)
    ),
    priorFindings,
    dispositions,
    responses,
    ...(gate ? { lastFailure: state.lastFailure } : {}),
    base: scope.base,
    head: baseline.head,
    paths: scope.paths,
    sourceRef: "assignment.before",
  };
}
export function validateAssignment(assignment: Assignment) {
  const { digest, promptDigest: _prompt, ...core } = assignment;
  if (hasContinuityContract(assignment.contractVersion)) {
    const c = assignment.continuity;
    const fingerprints = (["review_code", "review_ux"] as const).flatMap((
      role,
    ) =>
      (role === "review_code"
          ? assignment.before.codeReview
          : assignment.before.uxReview)
        ? [implementationReviewFingerprint(assignment.before, role)]
        : []
    );
    if (
      !assignment.round ||
      assignment.round.assignmentId !== assignment.taskId ||
      assignment.round.role !== assignment.role ||
      assignment.round.issueDigest !== assignment.before.issue.digest ||
      assignment.round.generation !== assignment.generation ||
      !c || c.assignmentId !== assignment.taskId ||
      c.issueDigest !== assignment.before.issue.digest ||
      c.generation !== assignment.generation ||
      c.rollbackId !== assignment.before.rollbackId ||
      c.planVersion !== assignment.before.planVersion ||
      c.packetDigest !==
        evidenceDigest(
          assignmentPacket(assignment.before, assignment.role, c),
        ) ||
      canonical(c.reviewFingerprints) !== canonical(fingerprints) ||
      (assignment.reviewCommit &&
        c.baseline?.head !== assignment.reviewCommit) ||
      ([
        "implement",
        "review_code",
        "review_ux",
        "plan_review_fixes",
        "implement_review_fixes",
      ].includes(assignment.role) && !c.baseline) ||
      (c.scope !== undefined &&
        (!(assignment.role === "review_code" ||
          assignment.role === "review_ux") ||
          canonical(c.scope) !==
            canonical(
              reviewScope(
                assignment.before,
                assignment.role,
                c.baseline,
                assignment.evidencePolicy === "bounded-review"
                  ? "bounded"
                  : !c.packetFormat && c.scope.kind === "delta"
                  ? "unmarked"
                  : "original",
              ),
            )))
    ) {
      throw new Error(
        "Review continuity does not match its assignment snapshot and baseline",
      );
    }
  } else if (assignment.continuity) {
    throw new Error("Legacy assignment cannot carry a new continuity contract");
  }
  if (
    evidenceDigest(AssignmentCoreSchema.parse(core)) !== digest
  ) throw new Error("Submission assignment digest does not match its binding");
}

/**
 * Supplies the plan version and reviewed commit that the assignment determines.
 * A supplied value must match; the input is never mutated. Applies to every
 * contract: stored receipts always contain both values, so replay is a no-op.
 */
export function fillAssignedEvidence(
  assignment: Assignment,
  raw: unknown,
): unknown {
  if (
    raw === null || typeof raw !== "object" || Array.isArray(raw) ||
    !("role" in raw) || !("evidence" in raw)
  ) return raw;
  const { role, evidence } = raw as { role: unknown; evidence: unknown };
  if (
    evidence === null || typeof evidence !== "object" ||
    Array.isArray(evidence) || role !== assignment.role ||
    !["review_plan", "review_code", "review_ux"].includes(assignment.role)
  ) return raw;
  const filled: Record<string, unknown> = { ...evidence };
  const planVersion = assignment.before.plan?.version;
  if (planVersion !== undefined) {
    if ("planVersion" in filled && filled.planVersion !== planVersion) {
      throw new Error(
        `Evidence must reference the current plan version (assigned ${planVersion}, submitted ${
          JSON.stringify(filled.planVersion)
        })`,
      );
    }
    filled.planVersion = planVersion;
  }
  if (role !== "review_plan" && assignment.reviewCommit !== undefined) {
    if ("commit" in filled && filled.commit !== assignment.reviewCommit) {
      throw new Error(
        "Pane reviewed a different commit than the dispatched task",
      );
    }
    filled.commit = assignment.reviewCommit;
  }
  return { ...raw, evidence: filled };
}

/** Explicitly validate before writing: Swamp resource schemas only warn. */
export function validateEvidence(assignment: Assignment, raw: unknown) {
  validateAssignment(assignment);
  const payload = RoleEvidenceSchema.parse(
    fillAssignedEvidence(assignment, raw),
  );
  if (payload.role !== assignment.role) {
    throw new Error("Evidence role does not match the assigned task");
  }
  const state = structuredClone(assignment.before);
  if (hasContinuityContract(assignment.contractVersion)) {
    if (payload.role === "plan_review_fixes") {
      validateRepairMappings(state, payload.evidence, true);
    }
    if (payload.role === "implement_review_fixes") {
      // Reject at submission what the transition would reject at import.
      validateRepairResult(state, payload.evidence);
      validateRepairResponses(state, payload.evidence, true);
    }
    if (payload.role === "review_code" || payload.role === "review_ux") {
      const scope = assignment.continuity!.scope;
      if (
        payload.evidence.scope &&
        canonical(payload.evidence.scope) !== canonical(scope)
      ) throw new Error("Reviewer scope differs from assignment");
      // Controller provenance: the base and paths the reviewer was assigned.
      if (scope) payload.evidence.scope = scope;
      validateImplementationReview(
        state,
        payload.role,
        payload.evidence,
        true,
        {
          bounded: assignment.evidencePolicy === "bounded-review",
        },
      );
      if (
        payload.evidence.baseline &&
        canonical(payload.evidence.baseline) !==
          canonical(assignment.continuity!.baseline)
      ) throw new Error("Reviewer baseline differs from assignment");
      // Controller provenance, never a claim of worker execution.
      payload.evidence.baseline = assignment.continuity!.baseline;
    }
    if ("advisoryEvidence" in payload.evidence) {
      for (const advisory of payload.evidence.advisoryEvidence ?? []) {
        validateAdvisory(
          advisory,
          state.issue.digest,
          "commit" in payload.evidence
            ? payload.evidence.commit
            : assignment.reviewCommit!,
        );
        if (!advisory.reuse && advisory.producingTask !== assignment.taskId) {
          throw new Error(
            "New advisory execution must name its producing assignment",
          );
        }
        if (advisory.reuse) {
          const sources = [
            state.codeReview,
            state.uxReview,
            ...(state.reviewHistory ?? []).map((h) => h.review),
            ...(state.reviewDecisions ?? []).flatMap((
              d,
            ) => [d.codeReview, d.uxReview, d.result]),
          ];
          const original = ({ reuse: _reuse, ...execution }: typeof advisory) =>
            execution;
          if (
            !sources.some((s) =>
              s?.advisoryEvidence?.some((e) =>
                canonical(original(e)) === canonical(original(advisory))
              )
            )
          ) {
            throw new Error(
              "Reused advisory execution must match retained original provenance",
            );
          }
        }
        if (
          advisory.reuse &&
          assignment.continuity?.baseline?.ancestry === "missing"
        ) {
          throw new Error(
            "Missing prior objects disable advisory reuse assistance",
          );
        }
      }
    }
  }
  // Pending assignments and accepted receipts share the policy saved at dispatch.
  const mediumDefects = assignment.evidencePolicy !== undefined;
  const delta = assignment.continuity?.packetFormat === "delta";
  if ((mediumDefects || delta) && "findings" in payload.evidence) {
    validateFindingEvidence(payload.evidence.findings, delta);
  }
  if (payload.role === "plan" && assignment.evidencePolicy === "brief-plan") {
    DraftSchema.parse(payload.evidence);
  } else if (payload.role === "plan" && initialPlanning(state)) {
    DetailedPlanSchema.parse(payload.evidence);
  } else if (payload.role === "plan") {
    const { revision } = RevisionPlanSchema.parse(payload.evidence);
    for (const finding of blockingPlanFindings(previousPlanFindings(state))) {
      if (!mediumDefects && finding.severity === "medium") continue;
      if (!revision.responses.some((r) => r.findingId === finding.id)) {
        throw new Error(
          `Revision must respond to blocking finding ${finding.id}`,
        );
      }
    }
  }
  if (payload.role === "review_plan") {
    validatePlanReview(state, payload.evidence);
  }
  if (
    (payload.role === "review_code" || payload.role === "review_ux") &&
    payload.evidence.commit !== assignment.reviewCommit
  ) {
    throw new Error(
      "Pane reviewed a different commit than the dispatched task",
    );
  }
  if (
    ["triage", "plan", "review_plan", "review_code", "review_ux"].includes(
      payload.role,
    ) && assignment.request
  ) {
    recordFeedback(state, assignment.request, state.planVersion);
  }
  if (payload.role === "implement" && state.repairReviewBase) {
    state.repairReviewBase.result = payload.evidence.commit;
  }
  // A UX review dispatched beside the technical one cannot build on its result
  // yet. Import applies it to the state the technical review produced.
  const beside = payload.role === "review_ux" && besideTechnical(assignment);
  if (
    beside &&
    (payload.evidence.planVersion !== state.plan?.version ||
      state.approval?.planVersion !== state.plan.version)
  ) {
    throw new Error("UX review requires the current approved plan");
  }
  const next = payload.role === "implement" || beside
    ? state
    : transition(state, payload.role, payload.evidence);
  // Replay the contract that accepted the receipt. Legacy transitions did not
  // archive reviews, but any history already bound into the snapshot is evidence.
  if (!hasContinuityContract(assignment.contractVersion)) {
    if (assignment.before.reviewHistory === undefined) {
      delete next.reviewHistory;
    } else {
      next.reviewHistory = structuredClone(assignment.before.reviewHistory);
    }
  }
  return { payload, next };
}

export function validateReceipt(assignment: Assignment, raw: unknown) {
  validateAssignment(assignment);
  const receipt = EvidenceReceiptSchema.parse(raw);
  const validated = validateEvidence(assignment, receipt.payload);
  if (
    receipt.taskId !== assignment.taskId ||
    receipt.assignmentDigest !== assignment.digest ||
    receipt.payloadDigest !== evidenceDigest(validated.payload) ||
    canonical(receipt.next) !== canonical(validated.next)
  ) throw new Error("Accepted receipt does not match its original assignment");
  return receipt;
}

function quote(value: string) {
  return `'${value.replaceAll("'", "'\\''")}'`;
}
export { quote as shellQuote };

/** Swamp against the local store, ignoring a shell configured for a remote server. */
export const SWAMP_LOCAL =
  `env -u SWAMP_SERVE_URL -u SWAMP_SERVER_URL -u SWAMP_REPO_DIR -u SWAMP_WORKFLOWS_DIR swamp`;

/**
 * Without assignment files (contracts 1 and 2), the text is unchanged so saved
 * continuations stay byte-identical. Contract 3 submits through the task's helper.
 */
export function submissionInstructions(
  task: AssignmentTask,
  target: z.infer<typeof EvidenceTargetSchema>,
  files?: AssignmentFiles,
) {
  if (files) return helperSubmissionInstructions(task, target, files);
  const envelope = {
    taskId: task.id,
    assignmentDigest: target.assignmentDigest,
    role: task.role,
    evidence: "replace this value with the role evidence object",
  };
  const command = SWAMP_LOCAL;
  const repo = `--repo-dir ${quote(target.controlDir)}`;
  return [
    "Submit evidence through Swamp before ending this task. Final chat text is presentation and is never imported as lifecycle evidence.",
    `Swamp submission target:\n${
      JSON.stringify({ ...target, taskId: task.id, role: task.role })
    }`,
    "You may invoke only this task's evidence submit method and data query. Approval, adjudication, rollback, restart, worktree preparation, merge, CI waivers and Agenda mutations belong to the controller. Do not invoke other lifecycle operations.",
    "Write a temporary JSON file outside the source tree with this envelope and the evidence schema below; temporary submission files are permitted during review:",
    JSON.stringify(envelope),
    `Evidence schema: ${
      JSON.stringify(z.toJSONSchema(
        assignmentEvidenceSchema(task, false),
      ))
    }`,
    `Submit (replace /tmp/submission.json with your file):\n${command} behavior run ${
      quote(target.behaviorName)
    } submit ${repo} --stdin --literal-inputs --json < /tmp/submission.json`,
    `Inspect acceptance, including after a lost acknowledgement:\n${command} data query ${
      quote(`behavior("${target.behaviorName}") && name == "submission"`)
    } ${repo} --select content --single --json`,
    "A successful submission records status accepted and a receipt with this task ID and assignment digest. Correct validation errors and resubmit while retaining your investigation. An identical replay returns the original receipt; changed evidence after acceptance is rejected. Query before retrying an interrupted acknowledgement. Never initialize another Swamp store.",
    "Finish only after inspecting the matching accepted receipt. Return readable prose; its formatting and contents do not carry lifecycle evidence.",
  ].join("\n\n");
}

/** The manifest's own path and sha256, as the prompt binds them. */
export function assignmentManifestReference(files: AssignmentFiles) {
  const text = canonical(files);
  return {
    path: `${files.directory}/manifest.json`,
    sha256: createHash("sha256").update(text).digest("hex"),
    text,
  };
}

function helperSubmissionInstructions(
  task: AssignmentTask,
  target: z.infer<typeof EvidenceTargetSchema>,
  files: AssignmentFiles,
) {
  const manifest = assignmentManifestReference(files);
  const helper = files.files.helper?.path ??
    `${target.controlDir}/scripts/issue_lifecycle/submit_evidence.py`;
  return [
    "Submit evidence with this task's helper before ending this task. Final chat text is presentation and is never imported as lifecycle evidence.",
    `Swamp submission target:\n${
      JSON.stringify({ ...target, taskId: task.id, role: task.role })
    }`,
    `Assignment manifest (${manifest.path}, sha256 ${manifest.sha256}):\n${manifest.text}`,
    "You may invoke only this task's evidence submit method and data query. Approval, adjudication, rollback, restart, worktree preparation, merge, CI waivers and Agenda mutations belong to the controller. Do not invoke other lifecycle operations.",
    `Start from the evidence template ${files.files.template.path}. Fill every empty string and the arrays you need, and keep the pre-filled identities exactly. planVersion and commit come from the assignment: you may omit them, but supplied values must match. Schema: ${files.files.schema.path}.`,
    `Submit and confirm acceptance in one step (evidence file outside the source tree, or \`-\` for stdin):\npython3 -I ${
      quote(helper)
    } --task-dir ${
      quote(files.directory)
    } --assignment-digest ${target.assignmentDigest} <evidence.json|->`,
    "It exits 0 and prints the accepted receipt only after this task's receipt is recorded. Otherwise it prints the validation error: correct the evidence and rerun. Rerunning identical evidence is safe and returns the original receipt. `--status` reports acceptance without submitting; use it after an interrupted run. " +
    (files.files.helper
      ? "After permission approval the helper waits up to 10 minutes for the controller to reconnect. If it times out, retry after the controller resumes. Do not run Swamp directly."
      : "`--print-commands` shows the equivalent swamp commands if the helper itself cannot start. Never initialize another Swamp store."),
    "Finish only after the helper reports accepted. Return readable prose; its formatting and contents do not carry lifecycle evidence.",
  ].join("\n\n");
}
