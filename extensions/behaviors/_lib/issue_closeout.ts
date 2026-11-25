/** Optional post-completion effects. The caller holds the existing issue lock. */
import { z } from "npm:zod@4.6.7";
import {
  CloseoutFenceSchema,
  CloseoutGitResultSchema,
  CloseoutOriginSchema,
  CloseoutTargetSchema,
  type LifecycleState,
  requireCompletedAgenda,
  StateSchema,
} from "./lifecycle.ts";
import {
  type Context,
  gitOperation,
  GitOperationError,
  loadState,
  normalizeReceipt,
  saveState,
  uniqueHandles,
} from "./runtime.ts";
import {
  ControlIdentitySchema,
  yinzCommand,
  type YinzRunner,
} from "./yinz_agent.ts";
import {
  handoffMatchesState,
  handoffStateFields,
  nextStep,
} from "./handoff_next.ts";

export const CloseoutArgsSchema = z.object({
  handoffId: z.uuid().optional(),
  decision: z.enum(["accept", "decline"]).optional(),
  request: z.string().trim().min(1).optional(),
  bind: CloseoutOriginSchema.optional(),
  // The invoking pane, supplied by the launcher. It may recapture an origin
  // whose first capture failed, and only for the recorded controller pane.
  control: ControlIdentitySchema.optional(),
}).strip();
export interface CloseoutDependencies {
  git: typeof gitOperation;
  run: YinzRunner;
  completed: typeof requireCompletedAgenda;
  id: () => string;
}
export const closeoutDependencies: CloseoutDependencies = {
  git: gitOperation,
  run: yinzCommand,
  completed: requireCompletedAgenda,
  id: () => crypto.randomUUID(),
};
const ReplySchema = z.object({
  outcome: z.string(),
  server_instance: z.string().optional(),
  output: z.string().nullable().optional(),
  message: z.string().nullable().optional(),
  closeout_target: CloseoutFenceSchema.optional(),
}).loose();
type Origin = z.infer<typeof CloseoutOriginSchema>;
type Control = z.infer<typeof ControlIdentitySchema>;
const SavedOriginSchema = z.object({
  origin: CloseoutOriginSchema.optional(),
  unavailable: z.string().optional(),
  control: z.unknown().optional(),
}).loose();
async function savedOrigin(context: Context) {
  const raw = await context.readResource("controller-origin");
  const saved = SavedOriginSchema.parse(raw ?? {});
  const control = ControlIdentitySchema.safeParse(saved.control);
  return {
    exists: raw != null,
    origin: saved.origin,
    unavailable: saved.unavailable,
    control: control.success ? control.data : undefined,
  };
}
function sameControl(a: Control, b: { session: string; paneId: string }) {
  return a.session === b.session && a.paneId === b.paneId;
}
async function command(
  context: Context,
  origin: { session: string },
  args: string[],
  deps: CloseoutDependencies,
) {
  const result = await deps.run(
    ["--session", origin.session, "agent", ...args, "--json"],
    undefined,
    context.signal,
  );
  // Nonzero structured target-not-found is still an observation. A lost CLI reply is not.
  try {
    return ReplySchema.parse(JSON.parse(result.stdout));
  } catch (cause) {
    throw new Error(
      `Cannot observe controller: ${result.stderr || result.stdout}`,
      { cause },
    );
  }
}
async function snapshot(
  context: Context,
  origin: { session: string; paneId: string },
  deps: CloseoutDependencies,
) {
  const support = await command(context, origin, ["closeout-support"], deps);
  if (
    support.outcome !== "ok" ||
    support.output !== "agent-controller-closeout-v1" ||
    !support.server_instance
  ) {
    throw new Error(
      "Server lacks guarded controller closeout support; retain resources or upgrade and bind the exact original controller",
    );
  }
  return command(context, origin, ["closeout-snapshot", origin.paneId], deps);
}
function successfulFence(observed: z.infer<typeof ReplySchema>) {
  if (observed.outcome !== "ok") {
    throw new Error(
      `Original controller unavailable; retain remaining resources: ${
        observed.message ?? observed.outcome
      }`,
    );
  }
  return CloseoutFenceSchema.parse(observed.closeout_target);
}
function capturedOrigin(
  control: Control,
  observed: z.infer<typeof ReplySchema>,
): Origin {
  const fence = successfulFence(observed);
  if (fence.pane_id !== control.paneId) {
    throw new Error("Original controller unavailable");
  }
  return {
    ...control,
    server_instance: fence.server_instance,
    provider: fence.provider,
    conversation: fence.conversation,
  };
}
/**
 * First successful control binding is frozen independently of future placement
 * settings. A failed capture (for example while the controller runs drive in
 * the background) is retried for the same pane; another pane never replaces it.
 */
export async function captureCloseoutOrigin(
  context: Context,
  control: { session: string; paneId: string },
  deps = closeoutDependencies,
) {
  let saved: Awaited<ReturnType<typeof savedOrigin>>;
  try {
    saved = await savedOrigin(context);
  } catch {
    // Any existing record, even an unreadable one, freezes the origin.
    return;
  }
  if (saved.origin) return;
  if (saved.exists && !(saved.control && sameControl(saved.control, control))) {
    return;
  }
  const pane = ControlIdentitySchema.parse({
    session: control.session,
    paneId: control.paneId,
  });
  let record: Record<string, unknown>;
  try {
    record = {
      origin: capturedOrigin(pane, await snapshot(context, pane, deps)),
    };
  } catch (error) {
    record = { unavailable: String(error), control: pane };
  }
  await context.writeResource("controller-origin", "controller-origin", record);
}
function unavailableOrigin(
  saved: Awaited<ReturnType<typeof savedOrigin>>,
  control: Control | undefined,
  cause?: unknown,
) {
  const diagnostic = [saved.unavailable, cause && String(cause)]
    .filter(Boolean).join(" Recapture: ");
  const prefix = `Original controller identity unavailable.${
    diagnostic ? ` ${diagnostic}` : ""
  }`;
  const oneCall =
    "closeout --decision accept --request '<the user's actual words>'";
  if (saved.control) {
    const pane = `${saved.control.session}/${saved.control.paneId}`;
    if (control && !sameControl(saved.control, control)) {
      return new Error(
        `${prefix} Only the recorded controller ${pane} can recapture it; this pane is ${control.session}/${control.paneId}. Run ${oneCall} in the foreground from ${pane}, or retain remaining resources.`,
      );
    }
    return new Error(
      `${prefix} Remaining resources are retained. Cleanup still runs in one call: from controller ${pane}, run ${oneCall} in the foreground (not as a background task); it recaptures the identity before any effect.`,
    );
  }
  return new Error(
    `${prefix} Retain remaining resources, or from the controller pane call closeout with bind containing its exact session, paneId, server_instance, provider and conversation; with the user's cleanup request, bind, decision and request together decide in one call.`,
  );
}
function binding(state: LifecycleState) {
  if (state.phase !== "done" || !state.outcome?.outcomeMet || !state.receipt) {
    throw new Error(
      "Closeout requires a confirmed merge, recorded outcome and completed Agenda task",
    );
  }
  return {
    issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
    issueDigest: state.issue.digest,
    attemptId: state.receipt.attemptId,
  };
}
function sameOrigin(
  origin: Origin,
  fence: z.infer<typeof CloseoutFenceSchema>,
) {
  return origin.paneId === fence.pane_id &&
    origin.server_instance === fence.server_instance &&
    origin.provider === fence.provider &&
    origin.conversation === fence.conversation;
}
async function validate(
  context: Context,
  state: LifecycleState,
  deps: CloseoutDependencies,
) {
  const request = binding(state);
  await deps.completed(state.issue);
  normalizeReceipt(
    await deps.git(context, {
      action: "closeout-receipt",
      ...request,
    }),
    state,
  );
  return request;
}
/** Check all visible panes, including non-agent shells. Unknown cwd/identity blocks deletion. */
async function otherUsers(
  context: Context,
  state: LifecycleState,
  origin: Origin,
  deps: CloseoutDependencies,
) {
  const taskSession = z.object({
    config: z.object({ session: z.string().min(1) }).loose(),
  }).loose();
  const driver = z.object({
    agent: z.object({ session: z.string().min(1) }).loose().optional(),
    implementation: taskSession.optional(),
    automaticRevision: z.object({ assignment: taskSession }).loose().optional(),
    revisionAuthorization: z.object({ assignment: taskSession }).loose()
      .optional(),
  }).loose().parse(await context.readResource("driver") ?? {});
  const task = taskSession.nullable().parse(
    await context.readResource("agent-task"),
  );
  const recovery = z.object({
    task: taskSession.optional(),
    replacement: taskSession.optional(),
  }).loose().parse(await context.readResource("recovery") ?? {});
  const sessions = new Set([
    origin.session,
    driver.agent?.session,
    task?.config.session,
    driver.implementation?.config.session,
    driver.automaticRevision?.assignment.config.session,
    driver.revisionAuthorization?.assignment.config.session,
    recovery.task?.config.session,
    recovery.replacement?.config.session,
  ].filter((session): session is string => session !== undefined));
  const target = state.closeout!.target.worktree;
  let canonical = target;
  try {
    canonical = await Deno.realPath(target);
  } catch (error) {
    if (!(error instanceof Deno.errors.NotFound)) throw error;
  }
  for (const session of sessions) {
    const result = await deps.run(
      ["--session", session, "action", "list-panes", "--json"],
      undefined,
      context.signal,
    );
    if (result.code !== 0) {
      throw new Error(
        `Cannot inspect session ${session} users: ${result.stderr}`,
      );
    }
    const panes = z.array(
      z.object({
        id: z.number().int(),
        is_plugin: z.boolean(),
        pane_cwd: z.string().nullable().optional(),
      }).loose(),
    ).parse(JSON.parse(result.stdout));
    for (const pane of panes) {
      if (
        pane.is_plugin ||
        (session === origin.session && `terminal_${pane.id}` === origin.paneId)
      ) continue;
      if (!pane.pane_cwd) {
        throw new Error(
          `Pane ${session}/terminal_${pane.id} has unknown working directory; inspect or close it before closeout`,
        );
      }
      const cwd = await Deno.realPath(pane.pane_cwd);
      if (cwd === canonical || cwd.startsWith(`${canonical}/`)) {
        throw new Error(
          `Pane ${session}/terminal_${pane.id} still uses ${target}; retain resources until it leaves`,
        );
      }
    }
  }
}
export async function offerCloseout(
  context: Context,
  state: LifecycleState,
  deps = closeoutDependencies,
  bind?: Origin,
  control?: Control,
) {
  await validate(context, state, deps);
  if (state.closeout && state.closeout.decision !== "invalidated") {
    return { state, dataHandles: [] };
  }
  const saved = await savedOrigin(context);
  // A failed capture can succeed after a binding created the closeout; the
  // offered controller stays frozen and a later capture never replaces it.
  if (
    saved.origin && state.closeout?.origin &&
    JSON.stringify(saved.origin) !== JSON.stringify(state.closeout.origin)
  ) {
    throw new Error("Binding cannot replace the original controller");
  }
  const remembered = state.closeout?.origin ?? saved.origin;
  let origin = bind ?? remembered;
  let captured: z.infer<typeof ReplySchema> | undefined;
  if (
    !origin && control && saved.control && sameControl(saved.control, control)
  ) {
    // The recorded controller is invoking closeout itself: its first capture
    // failed, so observe it now. The fence checks below still apply.
    try {
      captured = await snapshot(context, saved.control, deps);
      origin = capturedOrigin(saved.control, captured);
    } catch (error) {
      throw unavailableOrigin(saved, control, error);
    }
    await context.writeResource("controller-origin", "controller-origin", {
      origin,
    });
  }
  if (!origin) throw unavailableOrigin(saved, control);
  if (remembered && JSON.stringify(remembered) !== JSON.stringify(origin)) {
    throw new Error("Binding cannot replace the original controller");
  }
  const prior = state.closeout;
  // An accepted operation may have executed even without a returned helper result.
  // Keep its UUID/reservation and exact targets; rollback revoked authority, not facts.
  const recovering = prior &&
    (prior.authorizedRequest || prior.gitResult || prior.git === "complete");
  if (recovering) assertOperation(state);
  if (
    recovering && prior.git === "complete" &&
    ["closed", "absent"].includes(prior.pane)
  ) {
    return saveOfferedRecovery(context, state, deps);
  }
  const observed = captured ?? await snapshot(context, origin, deps);
  if (
    recovering && prior.git === "complete" &&
    prior.pane === "unknown" && observed.outcome === "target_not_found" &&
    observed.server_instance === prior.fence.server_instance
  ) {
    prior.pane = "absent";
    return saveOfferedRecovery(context, state, deps);
  }
  const fence = successfulFence(observed);
  if (!sameOrigin(origin, fence)) {
    throw new Error(
      "Original controller incarnation or conversation changed; retain resources",
    );
  }
  if (recovering) {
    return saveOfferedRecovery(context, state, deps);
  }
  const target = CloseoutTargetSchema.parse(
    await deps.git(context, {
      action: "closeout-preview",
      ...binding(state),
      failIfBusy: true,
    }),
  );
  if (state.closeout) (state.closeoutHistory ??= []).push(state.closeout);
  state.closeout = {
    id: deps.id(),
    offerId: deps.id(),
    issueDigest: state.issue.digest,
    attemptId: state.receipt!.attemptId,
    ...(state.rollbackId ? { rollbackId: state.rollbackId } : {}),
    origin,
    target,
    fence,
    decision: "offered",
    git: "pending",
    pane: "pending",
  };
  const savedState = await saveState(context, "offer_closeout", state);
  const handoff = await publishCloseoutOffer(context, state);
  return { state, dataHandles: [...savedState.dataHandles, handoff] };
}
async function saveOfferedRecovery(
  context: Context,
  state: LifecycleState,
  deps: CloseoutDependencies,
) {
  const c = state.closeout!;
  c.offerId = deps.id();
  c.rollbackId = state.rollbackId;
  // The original request and all executed/uncertain effects remain historical.
  c.decision = "offered";
  const saved = await saveState(context, "offer_closeout_recovery", state);
  return {
    state,
    dataHandles: [
      ...saved.dataHandles,
      await publishCloseoutOffer(context, state),
    ],
  };
}
function assertOperation(state: LifecycleState) {
  const c = state.closeout!;
  const receipt = state.receipt!;
  if (
    c.issueDigest !== state.issue.digest || c.attemptId !== receipt.attemptId ||
    c.target.worktree !== receipt.worktree ||
    c.target.branch !== receipt.branch ||
    c.target.head !== receipt.mergedCommit ||
    c.target.owner.issueKey !==
      `${state.issue.workspace}/${state.issue.itemId}` ||
    c.target.owner.worktree !== c.target.worktree ||
    c.target.owner.branch !== c.target.branch
  ) {
    throw new Error(
      "Saved closeout operation no longer matches the issue and merge target; retain its historical progress",
    );
  }
}
function assertCurrent(state: LifecycleState) {
  const closeout = state.closeout;
  if (
    !closeout || closeout.decision === "invalidated" ||
    closeout.issueDigest !== state.issue.digest ||
    closeout.attemptId !== state.receipt?.attemptId ||
    closeout.rollbackId !== state.rollbackId
  ) {
    throw new Error(
      "Closeout offer no longer matches the issue and merge identity",
    );
  }
  assertOperation(state);
  return closeout;
}
export function closeoutPresentation(state: LifecycleState) {
  const c = state.closeout!;
  const gitProgress = `Git: ${c.git}${
    c.gitResult
      ? ` (worktree ${c.gitResult.worktree}, branch ${c.gitResult.branch})`
      : ""
  }; pane: ${c.pane}.`;
  if (c.decision === "declined") {
    return `Closeout declined; remaining resources and the completed outcome are retained. ${gitProgress} Recorded Git effects and any unresolved ownership reservation remain preserved.`;
  }
  if (c.git === "complete" && ["closed", "absent"].includes(c.pane)) {
    return `Closeout complete: worktree ${c.target.worktree} and local branch ${c.target.branch} removed; original controller ${c.origin.session}/${c.origin.paneId} ${c.pane}. The completed outcome is retained.`;
  }
  const actions = c.git === "complete"
    ? `Worktree ${c.target.worktree} and local branch ${c.target.branch} are already removed. Accept closes the original controller ${c.origin.session}/${c.origin.paneId}. Decline keeps that pane and the completed outcome.`
    : c.authorizedRequest
    ? `Resume saved cleanup of ${c.target.worktree} and local branch ${c.target.branch}, then close the original controller ${c.origin.session}/${c.origin.paneId}. Prior Git effects may already have occurred; saved progress is shown below. Decline stops further cleanup and retains remaining resources, the completed outcome and any unresolved ownership reservation.`
    : `Delete ${c.target.worktree} including its build outputs, delete local branch ${c.target.branch}, then close the original controller ${c.origin.session}/${c.origin.paneId}. Decline retains all resources and the completed outcome.`;
  return `Offer ${c.offerId}: ${actions} Accepting ends that conversation. Call closeout with this handoffId, decision accept/decline and the actual user request. ${gitProgress}${
    c.failure
      ? ` ${c.failure.stage} failed: ${c.failure.message}. Use resume-closeout from another pane.`
      : ""
  }`;
}
function publishCloseoutOffer(context: Context, state: LifecycleState) {
  const c = state.closeout!;
  const decision = c.git === "complete" && ["closed", "absent"].includes(c.pane)
    ? "complete"
    : "authorize_closeout";
  return context.writeResource("handoff", "handoff", {
    id: c.offerId,
    status: "current",
    decision,
    reason: closeoutPresentation(state),
    createdAt: new Date().toISOString(),
    ...handoffStateFields(StateSchema.parse(state)),
    presentation: `${closeoutPresentation(state)}\n${
      nextStep({ id: c.offerId, decision }, state)
    }`,
  });
}
export async function closeout(
  context: Context,
  args: z.infer<typeof CloseoutArgsSchema>,
  deps = closeoutDependencies,
) {
  const state = await loadState(context);
  await validate(context, state, deps);
  if (!state.closeout || state.closeout.decision === "invalidated") {
    if (args.decision && !args.request) {
      throw new Error(
        "Closeout consent requires the actual user request",
      );
    }
    if (args.decision && args.handoffId) {
      throw new Error(
        "No current closeout offer: omit handoffId and pass the user's request to offer and decide in one call",
      );
    }
    if (
      args.decision && args.bind &&
      !(args.control && sameControl(args.control, args.bind))
    ) {
      // A caller-supplied binding names the pane to close; the user must see
      // that exact controller before deciding, unless it is the very pane
      // where the user asked for cleanup.
      throw new Error(
        "A binding creates an offer only unless it names the invoking pane: present it, then record the user's decision in a separate closeout call",
      );
    }
    if (args.decision && args.bind) {
      // A failed capture names its controller; another pane binding itself
      // must not replace it in one call.
      const saved = await savedOrigin(context);
      if (saved.control && !sameControl(saved.control, args.bind)) {
        throw new Error(
          `A binding of a pane other than the recorded controller ${saved.control.session}/${saved.control.paneId} creates an offer only: present it, then record the user's decision in a separate closeout call`,
        );
      }
    }
    if (args.decision === "accept" && state.closeout?.authorizedRequest) {
      // Re-completion recovers the earlier operation as a renewed offer,
      // which needs fresh consent; refuse before publishing it.
      throw new Error(
        "Closeout recovery renews an earlier acceptance: run closeout without a decision, present the offer, then accept with its handoffId",
      );
    }
    const offered = await offerCloseout(
      context,
      state,
      deps,
      args.bind,
      args.control,
    );
    if (!args.decision) return { dataHandles: offered.dataHandles };
    // The user's own cleanup request is the decision; the offer only records
    // the exact targets it covers. Every target check still runs below.
    const { bind: _bind, ...decision } = args;
    const decided = await decide(context, state, decision, deps);
    return {
      dataHandles: uniqueHandles([
        ...offered.dataHandles,
        ...decided.dataHandles,
      ]),
    };
  }
  return decide(context, state, args, deps);
}
async function decide(
  context: Context,
  state: LifecycleState,
  args: z.infer<typeof CloseoutArgsSchema>,
  deps: CloseoutDependencies,
) {
  const c = assertCurrent(state);
  if (
    c.decision === "offered" && c.git === "complete" && c.pane === "unknown"
  ) {
    // A prior self-close can become observable after the recovery offer was saved.
    // Absence is a fact to reconcile, never authority for another close.
    const observed = await snapshot(context, c.origin, deps);
    if (
      observed.outcome === "target_not_found" &&
      observed.server_instance === c.fence.server_instance
    ) {
      c.pane = "absent";
      return saveState(context, "closeout_pane_absent", state);
    }
  }
  if (c.git === "complete" && ["closed", "absent"].includes(c.pane)) {
    return { dataHandles: [] };
  }
  if (args.bind) {
    throw new Error("An existing offer freezes the original controller");
  }
  if (args.decision) {
    // An omitted handoffId answers a first offer: the behavior revalidates
    // its targets, so a stale presentation cannot widen what is deleted.
    // Accepting a renewed offer requires its id (checked below).
    if (
      !args.request ||
      (args.handoffId !== undefined && args.handoffId !== c.offerId)
    ) {
      throw new Error(
        "Closeout consent requires the actual user request and, when given, the current handoffId",
      );
    }
    if (c.decision === "declined") {
      if (args.decision !== "decline") {
        throw new Error(
          "Closeout was declined; retention is terminal for this offer",
        );
      }
      return { dataHandles: [] };
    }
    if (c.decision !== "offered") {
      throw new Error("Accepted closeout must reconcile its saved progress");
    }
    if (
      args.decision === "accept" && c.authorizedRequest &&
      args.handoffId !== c.offerId
    ) {
      // A renewed offer (expired pane fence or rollback recovery) needs fresh
      // consent: replaying the earlier request must not close the pane.
      throw new Error(
        `Closeout offer ${c.offerId} renews an earlier acceptance; present it and accept with its handoffId`,
      );
    }
    const handoff = z.object({
      id: z.string(),
      status: z.string(),
      state: z.unknown().optional(),
      stateDigest: z.string().optional(),
    }).loose().parse(await context.readResource("handoff"));
    if (
      handoff.id !== c.offerId || handoff.status !== "current" ||
      !handoffMatchesState(handoff, state)
    ) throw new Error("Closeout handoff is stale");
    if (args.decision === "decline") {
      c.decision = "declined";
      c.request = args.request;
      return saveState(context, "decline_closeout", state);
    }
    const observed = await snapshot(context, c.origin, deps);
    if (observed.outcome !== "ok") {
      throw new Error(
        `Original controller changed or unavailable; retain the pane: ${
          observed.message ?? observed.outcome
        }`,
      );
    }
    const fresh = CloseoutFenceSchema.parse(observed.closeout_target);
    if (observed.outcome !== "ok" || !sameOrigin(c.origin, fresh)) {
      throw new Error("Original controller changed; retain the pane");
    }
    // New explicit consent may renew an expired turn fence, never change pane/conversation.
    if (c.git !== "complete") await otherUsers(context, state, c.origin, deps);
    c.fence = fresh;
    c.request = args.request;
    c.authorizedRequest ??= args.request;
    c.decision = "accepted";
    c.pane = "pending";
    delete c.failure;
    await saveState(context, "accept_closeout", state);
  }
  if (c.decision === "offered") {
    return { dataHandles: [await publishCloseoutOffer(context, state)] };
  }
  if (c.decision !== "accepted") return { dataHandles: [] };
  if (["closed", "absent"].includes(c.pane)) return { dataHandles: [] };
  if (c.pane === "expired") {
    // Compatibility with saved accepted/expired offers from before renewable decisions.
    c.decision = "offered";
    c.offerId = deps.id();
    await saveState(context, "offer_closeout_recovery", state);
    return { dataHandles: [await publishCloseoutOffer(context, state)] };
  }
  if (c.git !== "complete") {
    try {
      await otherUsers(context, state, c.origin, deps);
      const result = CloseoutGitResultSchema.parse(
        await deps.git(context, {
          action: "closeout-cleanup",
          failIfBusy: true,
          ...binding(state),
          cleanupId: c.id,
          target: c.target,
        }),
      );
      if (
        result.cleanupId !== c.id ||
        JSON.stringify(result.target) !== JSON.stringify(c.target)
      ) throw new Error("Git cleanup returned another target");
      if (result.worktree !== "removed" || result.branch !== "removed") {
        throw new Error("Git cleanup returned unfinished progress");
      }
      c.gitResult = result;
      c.git = "complete";
      delete c.failure;
      await saveState(context, "closeout_git_complete", state);
    } catch (error) {
      if (error instanceof GitOperationError) {
        const progress = z.object({ closeout: CloseoutGitResultSchema })
          .safeParse(error.result);
        if (
          progress.success && progress.data.closeout.cleanupId === c.id &&
          JSON.stringify(progress.data.closeout.target) ===
            JSON.stringify(c.target)
        ) c.gitResult = progress.data.closeout;
      }
      c.failure = { stage: "git", message: String(error) };
      await saveState(context, "closeout_git_failed", state);
      throw new Error(
        `Git closeout failed; pane retained. Use resume-closeout: ${error}`,
        { cause: error },
      );
    }
  }
  let observed: z.infer<typeof ReplySchema>;
  try {
    observed = await snapshot(context, c.origin, deps);
  } catch (error) {
    c.failure = {
      stage: "pane",
      message:
        `Cannot observe the original controller; retain its unconfirmed result and use resume-closeout: ${error}`,
    };
    return saveState(context, "closeout_pane_observation_failed", state);
  }
  if (observed.server_instance !== c.fence.server_instance) {
    c.pane = "expired";
  } else if (observed.outcome === "target_not_found" && c.pane === "unknown") {
    c.pane = "absent";
    return saveState(context, "closeout_pane_absent", state);
  } else if (
    observed.outcome !== "ok" ||
    JSON.stringify(observed.closeout_target) !== JSON.stringify(c.fence)
  ) {
    c.pane = "expired";
  }
  if (c.pane === "expired") {
    c.failure = {
      stage: "pane",
      message:
        "Original pane fence expired; obtain fresh explicit consent for the same controller",
    };
    c.offerId = deps.id();
    c.decision = "offered";
    await saveState(context, "closeout_pane_expired", state);
    return { dataHandles: [await publishCloseoutOffer(context, state)] };
  }
  // Last durable write before self-close. The process may never observe its reply.
  c.pane = "unknown";
  delete c.failure;
  await saveState(context, "closeout_pane_intent", state);
  try {
    const result = await command(context, c.origin, [
      "closeout-close",
      "--fence",
      JSON.stringify(c.fence),
    ], deps);
    if (
      result.outcome !== "ok" ||
      result.server_instance !== c.fence.server_instance
    ) throw new Error(result.message ?? result.outcome);
    c.pane = "closed";
    return await saveState(context, "closeout_pane_closed", state);
  } catch (error) {
    c.failure = {
      stage: "pane",
      message:
        `Closure unconfirmed: ${error}. Recover with resume-closeout from another pane`,
    };
    return saveState(context, "closeout_pane_unknown", state);
  }
}
