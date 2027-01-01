import { closeout, CloseoutArgsSchema } from "./_lib/issue_closeout.ts";
/** Agenda-backed issue development with local Git integration and durable evidence. */
import { z } from "npm:zod@4.6.7";
import {
  adoptWorkerWorktree,
  createDriveMethod,
  DriverSchema,
  freshReviewRoute,
  HandoffSchema,
  ImplementArgsSchema,
  matchingImplementation,
  saveApproval,
} from "./_lib/issue_driver.ts";
import {
  advanceParallelReview,
  agentMethods,
  AgentTaskSchema,
  assertNoPendingAgent,
  assertNoPendingRecovery,
  defaultDependencies,
  type IssueAgentContext,
  type IssueAgentDependencies,
  ParallelReviewSchema,
  RecoverySchema,
  requireReviewCheckout,
} from "./_lib/issue_agents.ts";
import { compactIssue } from "./_lib/issue_compaction.ts";
import { completeIssue } from "./_lib/issue_completion.ts";
import {
  type DecisionAction,
  DecisionInputSchemas,
  isDecisionAction,
  resolveDecisionArgs,
} from "./_lib/decisions.ts";
import { canonical } from "./_lib/canonical.ts";
import { assertCheckPolicy } from "./_lib/check_policy.ts";
import {
  ActionSchemas,
  CheckSchema,
  createState,
  focusedMergeInput,
  type LifecycleState,
  type MergeFailure,
  planningGeneration,
  readAgenda,
  recordMergeFailure,
  refreshIssue,
  requireCurrentReviews,
  requireReviewAcceptance,
  reviewedHead as reviewTarget,
  reviewScope,
  StateSchema,
  transition,
  validateFindingEvidence,
  validateImplementationReview,
  verificationPlan,
} from "./_lib/lifecycle.ts";
import {
  type Context,
  EventSchema,
  gitOperation,
  GlobalArgsSchema,
  inspect,
  loadState,
  mergeLogName,
  normalizeFailure,
  normalizeReceipt,
  reportAgendaStatus,
  requireBootstrap,
  requireUnfenced,
  saveState,
  withIssue,
} from "./_lib/runtime.ts";
import { RoundRecord } from "./_lib/review_continuity.ts";
import {
  loadVerificationSettings,
  preReviewConflict,
  runVerification,
} from "./_lib/verification.ts";
import { WorkerSelectionSchema } from "./_lib/worker_selection.ts";
import { checkWorkerKind, ControlIdentitySchema } from "./_lib/yinz_agent.ts";

// Swamp delivers globals alongside method arguments. Strip them here; the
// pure transitions still validate their own inputs with strict schemas.
const Empty = z.object({}).strip();
const StartArgs = z.object({
  // An explicit origin, or "" when start creates or adopts the canonical one.
  workerWorktree: z.string().trim().default(""),
  newWorktree: z.boolean().default(false),
  // The workflow supplies {} when no default was selected.
  agent: z.union([
    WorkerSelectionSchema,
    z.object({}).strict().transform(() => undefined),
  ]).optional(),
  // The pane whose session must know a plugin agent kind; {} without one.
  control: z.union([
    ControlIdentitySchema,
    z.object({}).strict().transform(() => undefined),
  ]).optional(),
})
  .strip();
// Checked only on a first start: a repeated start never consults its origin.
const StartOrigin = StartArgs.refine(
  (args) => args.newWorktree !== (args.workerWorktree !== ""),
  "Supply exactly one of workerWorktree or newWorktree",
);
const ClaimSchema = z.object({
  worktree: z.string().min(1),
  branch: z.string().optional(),
  created: z.boolean().optional(),
});
// The workflow always supplies focusedChecks; false selects the full CI gate.
const AdoptArgs = ActionSchemas.adopt.extend({
  focusedChecks: z.boolean().default(false),
}).strip();
const IntegrateArgs = z.object({ skipCiRequest: z.string().trim().default("") })
  .strip();

function mutableState(context: Context, replacesReviews = false) {
  return assertNoPendingAgent(context, replacesReviews);
}

async function currentIssue(state: LifecycleState, allowCompleted = false) {
  const issue = await readAgenda(
    state.issue.workspace,
    state.issue.itemId,
    allowCompleted,
  );
  if (issue.digest !== state.issue.digest) {
    throw new Error(
      "Agenda description changed; refresh the issue and review its revised plan",
    );
  }
  return issue;
}

async function reviewedHead(
  context: Context,
  state: LifecycleState,
  commit: string,
) {
  if (!state.implementation) throw new Error("Start implementation first");
  const repo = await inspect(context, state.implementation.worktree);
  if (
    !repo.clean || repo.branch !== state.implementation.branch ||
    repo.head !== commit
  ) {
    throw new Error(
      "Review and authorization must reference the clean implementation worktree's current commit",
    );
  }
}

/** Decision actions take handoff-bound inputs; the rest take their strict transition input. */
type TransitionInput<K extends keyof typeof ActionSchemas> = K extends
  DecisionAction ? z.input<(typeof DecisionInputSchemas)[K]>
  : z.infer<(typeof ActionSchemas)[K]>;

function recordedTransition<K extends keyof typeof ActionSchemas>(
  action: K,
  description: string,
) {
  return {
    kind: "update" as const,
    description,
    arguments: isDecisionAction(action)
      ? DecisionInputSchemas[action]
      : ActionSchemas[action].strip(),
    execute: (args: TransitionInput<K>, context: Context) =>
      withIssue(context, async () => {
        const state = await mutableState(context);
        await currentIssue(state);
        if (action === "ready") {
          requireBootstrap(context, state.verification?.bootstrap?.pin);
          await requireUnfenced(context, state);
        }
        let input: unknown = args;
        if (isDecisionAction(action)) {
          // Legacy explicit inputs never parse the handoff.
          const raw = await context.readResource("handoff");
          input = resolveDecisionArgs(
            action,
            args,
            state,
            () => raw == null ? undefined : HandoffSchema.parse(raw),
          );
        }
        if (
          action === "approve" &&
          ActionSchemas.approve.parse(input).focusedChecks
        ) {
          requireBootstrap(context, undefined);
        }
        if (
          action === "plan" || action === "review_plan" ||
          action === "plan_review_fixes" ||
          action === "implement_review_fixes"
        ) {
          // Submission-time policy for new plans; transition() replays persisted
          // plans without it. Malformed checks fall through to transition's error.
          const plan = z.object({ checks: z.array(CheckSchema) }).loose()
            .safeParse(input);
          // Brief plans receive their checks in the correctness pass.
          if (plan.success) assertCheckPolicy(plan.data.checks);
        }
        if (
          action === "review_code" || action === "review_ux" ||
          action === "ready" || action === "plan_review_fixes"
        ) {
          const commit = action === "plan_review_fixes"
            ? (reviewTarget(state) ?? "")
            : z.object({ commit: z.string() }).parse(input).commit;
          await reviewedHead(context, state, commit);
        }
        if (action === "decide_review" || action === "approve_review_fixes") {
          await reviewedHead(context, state, reviewTarget(state)!);
        }
        const next = transition(state, action, input);
        if (action === "review_plan") {
          validateFindingEvidence(next.planReview!.findings);
        }
        if (action === "review_code" || action === "review_ux") {
          const review = action === "review_code"
            ? next.codeReview!
            : next.uxReview!;
          const delta = review.scope?.kind === "delta";
          if (delta) {
            const expected = reviewScope(state, action, review.baseline);
            if (
              review.baseline?.head !== review.commit ||
              JSON.stringify(review.scope) !== JSON.stringify(expected)
            ) {
              throw new Error(
                "Delta review needs a matching repair baseline and prior findings",
              );
            }
            validateImplementationReview(state, action, review, true, {
              bounded: true,
            });
          }
          validateFindingEvidence(review.findings, delta);
        }
        return action === "approve"
          ? saveApproval(context, next)
          : saveState(context, action, next);
      }),
  };
}

/** Recheck a fresh review candidate under the issue lock, never an old handoff. */
async function repairReason(
  context: Context,
  state: LifecycleState,
  dependencies: IssueAgentDependencies,
  assignment: z.infer<typeof AgentTaskSchema> | undefined,
  driver: z.infer<typeof DriverSchema>,
  reason?: string,
) {
  const binding = state.implementation;
  if (
    state.phase !== "implementing" || !state.plan || !binding ||
    state.approval?.planVersion !== state.plan.version || state.codeReview ||
    state.verification?.status === "failed" || state.attempt
  ) return reason;

  const recovery = await context.readResource("recovery");
  const repo = await dependencies.inspect(context, binding.worktree);
  context.signal.throwIfAborted();
  const skipProbe = (problem: string) => {
    // An explicit reason can still request work on an ineligible checkout.
    if (reason) return reason;
    throw new Error(
      `No pre-review probe ran. Inspect ${binding.worktree} before you run drive again. ${problem}`,
    );
  };
  if (repo.worktree !== binding.worktree) {
    return skipProbe(`Issue worktree path changed to ${repo.worktree}`);
  }
  if (repo.branch !== binding.branch) {
    return skipProbe(
      `Issue worktree branch changed. Restore ${binding.branch}`,
    );
  }
  if (!repo.clean) {
    return skipProbe(
      "Issue worktree is not clean. Commit the intended changes",
    );
  }
  const route = freshReviewRoute(
    state,
    repo,
    assignment,
    driver,
    recovery == null ? undefined : RecoverySchema.parse(recovery),
  );
  if (route.role === "blocked") return skipProbe(route.reason);
  if (route.role === "implement") {
    if (binding.head && repo.head !== binding.head) {
      return skipProbe(
        `Issue worktree moved from ${binding.head} to ${repo.head}`,
      );
    }
    return reason;
  }

  const head = repo.head;
  const conflict = await preReviewConflict(context, dependencies, head);
  const current = await dependencies.inspect(context, binding.worktree);
  context.signal.throwIfAborted();
  requireReviewCheckout(current, binding, head);
  if (conflict) {
    return [reason, conflict, `Repair request ${dependencies.id()}`]
      .filter(Boolean).join("\n\n");
  }
  if (!reason) {
    throw new Error(
      "No pre-review conflict confirmed. Run drive or supply a repair reason",
    );
  }
  return reason;
}

/** Saves a new implementation or planning round and retires a UX review left by the old one. */
async function saveReplacing(
  context: Context,
  action: "repair" | "refresh",
  next: LifecycleState,
) {
  // If this stops between the writes, the next drive retires the review.
  const { dataHandles } = await saveState(context, action, next);
  return {
    dataHandles: [
      ...dataHandles,
      ...await advanceParallelReview(context, next),
    ],
  };
}

export function createRefreshMethod(dependencies = defaultDependencies) {
  return {
    kind: "update" as const,
    description:
      "Refresh changed Agenda requirements and invalidate decisions based on the old description",
    arguments: Empty,
    execute: (_args: Record<string, never>, context: Context) =>
      dependencies.withIssue(context, async () => {
        const state = await mutableState(context, true);
        await requireUnfenced(context, state, dependencies.gitOperation);
        const issue = await dependencies.readAgenda(
          state.issue.workspace,
          state.issue.itemId,
        );
        return saveReplacing(context, "refresh", refreshIssue(state, issue));
      }),
  };
}

export function createRepairMethod(dependencies = defaultDependencies) {
  return {
    kind: "update" as const,
    description:
      "Return to implementation with a confirmed pre-review conflict, recorded verification or merge failure, or operator reason",
    arguments: ActionSchemas.repair.strip(),
    execute: (args: z.infer<typeof ActionSchemas.repair>, context: Context) =>
      dependencies.withIssue(context, async () => {
        const state = await mutableState(context, true);
        await requireUnfenced(context, state, dependencies.gitOperation);
        if (state.attempt) {
          const raw = await dependencies.gitOperation(context, {
            action: "receipt",
            attemptId: state.attempt.id,
          });
          const { status } = z.object({ status: z.string() }).parse(raw);
          if (status === "merged") {
            return saveState(
              context,
              "reconcile_merge",
              transition(state, "merged", {
                receipt: normalizeReceipt(raw, state),
              }),
            );
          }
        }
        const raw = await context.readResource("agent-task");
        const assignment = raw == null ? undefined : AgentTaskSchema.parse(raw);
        const driver = DriverSchema.parse(
          await context.readResource("driver") ?? {},
        );
        const reason = await repairReason(
          context,
          state,
          dependencies,
          assignment,
          driver,
          args.reason,
        );
        context.signal.throwIfAborted();
        const next = transition(state, "repair", { reason });
        // A retry before drive can recreate the completed task's state even
        // when the current lastFailure differs or the checkout skipped probing.
        if (matchingImplementation(next, assignment, driver)) {
          next.lastFailure += `\n\nRepair request ${dependencies.id()}`;
        }
        return saveReplacing(context, "repair", next);
      }),
  };
}

/** Local behavior; the issue's state and every decision are versioned Swamp data. */
export const behavior = {
  type: "@yinz/issue-lifecycle",
  version: "2027.01.01.1",
  globalArguments: GlobalArgsSchema,
  resources: {
    rounds: {
      description:
        "Append-only assignment reservations and evidence-backed cause corrections",
      schema: z.object({ records: z.array(RoundRecord) }).strict(),
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    driver: {
      description:
        "Selected pane settings and the foreground driver's current assignment",
      schema: DriverSchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    handoff: {
      description:
        "Human decision or blocker with its exact lifecycle and worker evidence",
      schema: HandoffSchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    recovery: {
      description:
        "Requested rollback, previous state and assignment, and resumable replacement intent",
      schema: RecoverySchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    "agent-task": {
      description:
        "Current pane assignment and its acknowledged typed Swamp evidence",
      schema: AgentTaskSchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    "parallel-review": {
      description:
        "UX review running beside the technical review in agent-task; empty otherwise",
      schema: ParallelReviewSchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    state: {
      description: "Current issue lifecycle",
      schema: StateSchema,
      lifetime: "infinite",
      garbageCollection: 1000,
    },
    snapshot: {
      description:
        "Lifecycle state a pane task was dispatched against, named snapshot-<sha256> by its canonical digest",
      schema: StateSchema,
      lifetime: "infinite",
      garbageCollection: 1,
    },
    event: {
      description: "Immutable decision and state snapshot",
      schema: EventSchema,
      lifetime: "infinite",
      garbageCollection: 1,
    },
  },
  files: {
    "command-log": {
      description: "Git and CI output for a merge attempt",
      contentType: "text/plain",
      lifetime: "infinite",
      garbageCollection: 100,
      streaming: true,
    },
    "check-log": {
      description:
        "Output of one deterministic plan check in a verification run",
      contentType: "text/plain",
      lifetime: "infinite",
      garbageCollection: 1000,
      streaming: true,
    },
    "review-diff": {
      description:
        "A review diff body stored once, named review-diff-<sha256> by the digest of its decoded bytes",
      contentType: "application/octet-stream",
      lifetime: "infinite",
      garbageCollection: 1,
    },
  },
  methods: {
    drive: createDriveMethod(),
    compact: {
      kind: "update",
      description:
        "Move review diff bodies and lifecycle snapshots out of an issue's records, preserving every fingerprint; idempotent",
      arguments: Empty,
      execute: (_args: unknown, context: IssueAgentContext) =>
        withIssue(
          context,
          () =>
            compactIssue(context, {
              id: () => crypto.randomUUID(),
              now: () => new Date().toISOString(),
            }),
        ),
    },
    closeout: {
      kind: "update",
      description:
        "Remove merged issue resources and close the requesting pane",
      arguments: CloseoutArgsSchema,
      execute: (args: z.infer<typeof CloseoutArgsSchema>, context: Context) =>
        withIssue(
          context,
          () => closeout(context, CloseoutArgsSchema.parse(args)),
        ),
    },
    resume_closeout: {
      kind: "update",
      description: "Finish the saved closeout for its requesting pane",
      arguments: Empty,
      execute: (_args: unknown, context: Context) =>
        withIssue(context, () => closeout(context, {}, true)),
    },
    ...agentMethods,
    start: {
      kind: "create",
      description:
        "Capture a pending Agenda issue, or return its existing lifecycle unchanged",
      arguments: StartArgs,
      execute: (args: z.input<typeof StartArgs>, context: Context) =>
        withIssue(context, async () => {
          const issueKey =
            `${context.globalArgs.workspace}/${context.globalArgs.itemId}`;
          const previous = await context.readResource("state");
          if (previous !== null && previous !== undefined) {
            const existing = await loadState(context);
            // A start that saved state but stopped before confirming left its
            // claim pending, and so reclaimable; confirm it now.
            if (
              existing.workerWorktree && !existing.closeout?.authorizedRequest
            ) {
              await gitOperation(context, {
                action: "confirm",
                worktree: existing.workerWorktree,
                issueKey,
              });
            }
            // Repeated start never replaces the origin; say which one workers keep.
            context.logger.info(
              "Resuming existing issue {issue}; workers keep {worktree}",
              {
                issue: context.definition.name,
                worktree: existing.workerWorktree ?? "the legacy selection",
              },
            );
            return { dataHandles: [] };
          }
          const issue = await readAgenda(
            context.globalArgs.workspace,
            context.globalArgs.itemId,
          );
          // Parsed after Agenda, so a non-pending item never creates a worktree.
          const parsed = StartOrigin.parse(args);
          if (parsed.agent) {
            await checkWorkerKind(
              parsed.agent.kind,
              parsed.control?.session,
              context.signal,
            );
          }
          // Claim the origin before saving state, so a worktree serves one issue.
          // The claim stays reclaimable until the saved state confirms it.
          const origin = ClaimSchema.parse(
            await gitOperation(
              context,
              parsed.newWorktree
                ? {
                  action: "claim-new",
                  itemId: context.globalArgs.itemId,
                  issueKey,
                }
                : {
                  action: "claim",
                  worktree: parsed.workerWorktree,
                  issueKey,
                },
            ),
          );
          if (origin.created) {
            context.logger.info(
              "Created {worktree} on {branch} from local main",
              origin,
            );
          }
          const saved = await saveState(
            context,
            "start",
            createState(issue, origin.worktree, parsed.agent),
          );
          await gitOperation(context, {
            action: "confirm",
            worktree: origin.worktree,
            issueKey,
          });
          return saved;
        }),
    },
    triage: recordedTransition(
      "triage",
      "Record classification and findings from the codebase",
    ),
    plan: recordedTransition(
      "plan",
      "Write a new plan version and invalidate old review and approval",
    ),
    review_plan: recordedTransition(
      "review_plan",
      "Correct the draft once and record its verification checks and any unresolved findings",
    ),
    adjudicate_plan: recordedTransition(
      "adjudicate_plan",
      "Record evidence-based controller dispositions for the exact current plan review",
    ),
    approve: recordedTransition(
      "approve",
      "Record explicit authorization of the reviewed plan",
    ),
    adopt: {
      kind: "update",
      description:
        "Record committed work that predates this lifecycle, with the user's request to skip planning, plan review and implementation; drive then starts at code review",
      arguments: AdoptArgs,
      execute: (
        args: z.input<typeof AdoptArgs>,
        context: Context,
      ) =>
        withIssue(context, async () => {
          const state = await loadState(context);
          await currentIssue(state);
          const { focusedChecks, ...input } = AdoptArgs.parse(args);
          const worktree = await Deno.realPath(input.worktree);
          const recorded = state.adoption;
          if (
            state.plan && recorded?.planVersion === state.plan.version
          ) {
            const { version: _version, ...plan } = state.plan;
            // A retry must never silently drop a corrected plan or merge gate.
            if (
              recorded.request !== input.request ||
              recorded.commit !== input.commit ||
              recorded.worktree !== worktree ||
              recorded.branch !== input.branch ||
              canonical(plan) !== canonical(input.plan) ||
              Boolean(state.approval?.focusedChecks) !== focusedChecks
            ) {
              throw new Error(
                `Commit ${recorded.commit} is already adopted with a different record; run drive to continue with it, or roll back to plan and run adopt again to replace it`,
              );
            }
            // This changes nothing, so an interrupted drive may have left a
            // worker running; the next drive resumes it.
            await assertNoPendingRecovery(context);
            context.logger.info(
              "Commit {commit} is already adopted; continuing from phase {phase}",
              { commit: recorded.commit, phase: state.phase },
            );
            return { dataHandles: [] };
          }
          await mutableState(context);
          assertCheckPolicy(input.plan.checks);
          // Validate the phase and evidence before claiming Git ownership.
          const next = transition(state, "adopt", {
            ...input,
            worktree,
            ...(focusedChecks ? { focusedChecks } : {}),
          });
          const repo = await inspect(context, worktree);
          if (
            !repo.clean || repo.branch !== input.branch ||
            repo.branch === "main" || repo.head !== input.commit
          ) {
            throw new Error(
              "Adoption requires a clean feature worktree at the recorded commit; commit the intended changes and run adopt again",
            );
          }
          if (repo.head === repo.main) {
            throw new Error("The worktree has no commits to adopt");
          }
          await gitOperation(context, {
            action: "prepare",
            worktree,
            branch: input.branch,
            issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
          });
          return saveApproval(context, next, "adopt");
        }),
    },
    implement: {
      kind: "update",
      description:
        "Adopt the recorded worker worktree for implementation (legacy issues may create one)",
      arguments: ImplementArgsSchema.strip(),
      execute: (
        args: z.infer<typeof ImplementArgsSchema>,
        context: Context,
      ) =>
        withIssue(context, async () => {
          const state = await mutableState(context);
          await currentIssue(state);
          // New lifecycles adopt their existing origin. Only legacy lifecycles
          // without an implementation may still create a worktree.
          return adoptWorkerWorktree(
            context,
            state,
            ImplementArgsSchema.parse(args),
            { realPath: (path) => Deno.realPath(path), inspect, gitOperation },
          );
        }),
    },
    decide_review: recordedTransition(
      "decide_review",
      "Record the user's selected review repairs and ignored findings; selected repairs go straight to the repair worker",
    ),
    plan_review_fixes: recordedTransition(
      "plan_review_fixes",
      "Legacy: record a repair plan for an issue saved before repair planning was retired",
    ),
    approve_review_fixes: recordedTransition(
      "approve_review_fixes",
      "Legacy: approve a saved repair plan; drive repairs selected findings without it",
    ),
    review_code: recordedTransition(
      "review_code",
      "Record coverage of every plan step at a committed HEAD",
    ),
    review_ux: recordedTransition(
      "review_ux",
      "Record the separate UX assessment of the committed implementation",
    ),
    verify: {
      kind: "action",
      description:
        "Probe rebase conflicts with local main, then run the approved checks and any applicable baselines at the reviewed commit",
      arguments: Empty,
      execute: (_args: Record<string, never>, context: Context) =>
        withIssue(context, async () => {
          const state = await mutableState(context);
          await requireUnfenced(context, state);
          await currentIssue(state);
          if (!state.codeReview) {
            throw new Error("Record a code review before verifying");
          }
          await reviewedHead(context, state, reviewTarget(state)!);
          try {
            return await runVerification(context, state, {
              reportAgendaStatus,
              gitOperation,
              id: () => crypto.randomUUID(),
              now: () => new Date().toISOString(),
              verificationSettings: (c) =>
                loadVerificationSettings(c, gitOperation),
            });
          } catch (error) {
            if (context.signal.aborted) {
              // The replacement verification may have been saved before the interruption.
              try {
                const saved = await loadState(context);
                if (saved.verification?.status === "failed") {
                  await reportAgendaStatus(context, "waiting", "cleanup");
                }
              } catch (readError) {
                context.logger.info(
                  "Could not read verification after cancellation: {error}",
                  {
                    error: String(readError),
                  },
                );
              }
            }
            throw error;
          }
        }),
    },
    ready: recordedTransition(
      "ready",
      "Authorize the reviewed commit for rebase, the selected gate, and merge",
    ),
    refresh: createRefreshMethod(),
    repair: createRepairMethod(),
    integrate: {
      kind: "action",
      description:
        "Wait in the merge queue, rebase, run the selected merge gate, and fast-forward local main in queue order",
      arguments: IntegrateArgs,
      execute: (args: z.infer<typeof IntegrateArgs>, context: Context) =>
        withIssue(context, async () => {
          let state = await mutableState(context);
          const scoped = state.receipt?.bootstrapPin ??
            state.verification?.bootstrap?.pin;
          requireBootstrap(context, scoped);
          if (
            scoped && !state.receipt &&
            args.skipCiRequest !== state.verification?.bootstrap?.waiver
          ) {
            throw new Error(
              "Provide the literal CI waiver recorded for this bootstrap",
            );
          }
          if (!scoped) await requireUnfenced(context, state);
          if (state.phase === "merged" || state.phase === "done") {
            if (!state.receipt) throw new Error("Merged issue has no receipt");
            const raw = await gitOperation(context, {
              action: "receipt",
              attemptId: state.receipt.attemptId,
            });
            normalizeReceipt(raw, state);
            return { dataHandles: [] };
          }
          if (!state.attempt) {
            await currentIssue(state);
            const commit = state.mergeAuthorization?.commit;
            if (!commit) {
              throw new Error(
                "Authorize the reviewed commit with ready before merging",
              );
            }
            await reviewedHead(context, state, commit);
            state = transition(state, "begin_merge", {
              attempt: {
                id: crypto.randomUUID(),
                originalHead: commit,
                startedAt: new Date().toISOString(),
                ...(scoped ? { bootstrapPin: scoped } : {}),
                ...(state.approval?.focusedChecks
                  ? { focusedVerificationId: state.verification?.id }
                  : {}),
                ...(args.skipCiRequest
                  ? { skipCiRequest: args.skipCiRequest }
                  : {}),
              },
            });
            if (scoped) {
              await gitOperation(context, {
                action: "bootstrap-reserve",
                ...mergeInput(state, state.attempt!),
                ...bootstrapMergeInput(state),
              });
            }
            // Persist intent before invoking Git: recovery never guesses an attempt.
            await saveState(context, "begin_merge", state);
          }
          const attempt = state.attempt!;
          try {
            if (
              args.skipCiRequest && args.skipCiRequest !== attempt.skipCiRequest
            ) {
              throw new Error(
                "Cannot change the CI exception on an existing attempt; repair and authorize a new attempt",
              );
            }
            return await reconcileOrIntegrate(context, state, attempt);
          } catch (error) {
            if (!scoped) {
              await reportAgendaStatus(context, "waiting", "cleanup");
            }
            throw error;
          }
        }),
    },
    summarize: {
      kind: "update",
      description:
        "Check the delivered outcome and complete the original Agenda task after a confirmed merge",
      arguments: ActionSchemas.done.strip(),
      execute: (args: z.infer<typeof ActionSchemas.done>, context: Context) =>
        withIssue(context, async () => {
          const state = await mutableState(context);
          const { dataHandles } = await completeIssue(context, state, args);
          return { dataHandles };
        }),
    },
  },
};

function mergeInput(
  state: LifecycleState,
  attempt: NonNullable<LifecycleState["attempt"]>,
) {
  const implementation = state.implementation!;
  return {
    worktree: implementation.worktree,
    expectedBranch: implementation.branch,
    expectedHead: attempt.originalHead,
    attemptId: attempt.id,
    issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
    issueDigest: state.issue.digest,
    agendaWorkspace: state.issue.workspace,
    agendaItemId: state.issue.itemId,
    ...(attempt.skipCiRequest ? { skipCiRequest: attempt.skipCiRequest } : {}),
  };
}

function bootstrapMergeInput(state: LifecycleState) {
  return {
    generation: planningGeneration(state),
    planVersion: state.plan!.version,
    mergeRequest: state.mergeAuthorization!.request,
    verificationId: state.verification!.id,
    checks: verificationPlan(state).checks,
  };
}

async function reconcileOrIntegrate(
  context: Context,
  state: LifecycleState,
  attempt: NonNullable<LifecycleState["attempt"]>,
) {
  if (attempt.bootstrapPin) {
    requireBootstrap(context, attempt.bootstrapPin);
    requireCurrentReviews(state, attempt.originalHead);
    requireReviewAcceptance(state);
    const raw = await gitOperation(context, {
      action: "integrate",
      ...mergeInput(state, attempt),
      ...bootstrapMergeInput(state),
    });
    return saveState(
      context,
      "merged",
      transition(state, "merged", {
        receipt: normalizeReceipt(raw, state),
      }),
    );
  }
  // A landed receipt remains a historical fact, even without new review fields.
  const existing = await gitOperation(context, {
    action: "receipt",
    attemptId: attempt.id,
  });
  if (
    z.object({ status: z.string() }).parse(existing).status === "merged"
  ) {
    return saveState(
      context,
      "reconcile_merge",
      transition(state, "merged", {
        receipt: normalizeReceipt(existing, state),
      }),
    );
  }
  requireCurrentReviews(state, attempt.originalHead);
  requireReviewAcceptance(state);
  const focused = focusedMergeInput(state, attempt);
  await reportAgendaStatus(context, "in-progress");
  try {
    const raw = await gitOperation(context, {
      action: "integrate",
      ...mergeInput(state, attempt),
      ...(focused ? { focusedGate: focused } : {}),
    }, mergeLogName(attempt.id));
    const receipt = normalizeReceipt(raw, state);
    return await saveState(
      context,
      "merged",
      transition(state, "merged", { receipt }),
    );
  } catch (error) {
    // Keep intent and failure evidence. repair checks the durable Git receipt
    // before clearing them, including a merge interrupted before Swamp saved it.
    const message = error instanceof Error ? error.message : String(error);
    const failure = await failedReceipt(context, state, attempt.id);
    await saveState(
      context,
      "merge_failed",
      failure
        ? recordMergeFailure(state, failure)
        : { ...state, lastFailure: message },
    );
    throw error;
  }
}

/**
 * The active attempt's failed Git receipt, or undefined when Git recorded no
 * failure (a lock timeout before the attempt began) or cannot be read now.
 * It reads without the merge lock, which the next queued merge may hold.
 */
async function failedReceipt(
  context: Context,
  state: LifecycleState,
  attemptId: string,
): Promise<MergeFailure | undefined> {
  try {
    const raw = await gitOperation(context, {
      action: "receipt",
      attemptId,
      failedOnly: true,
    });
    const { status } = z.object({ status: z.string() }).loose().parse(raw);
    return status === "failed" ? normalizeFailure(raw, state) : undefined;
  } catch (error) {
    context.logger.info(
      "Cannot read the failed merge receipt for {issue}: {error}",
      {
        issue: context.definition.name,
        error: error instanceof Error ? error.message : String(error),
      },
    );
    return undefined;
  }
}
