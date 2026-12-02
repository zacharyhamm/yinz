import { z } from "npm:zod@4.6.7";
import { CloseoutGitResultSchema, type LifecycleState } from "./lifecycle.ts";
import {
  type Context,
  gitOperation,
  GitOperationError,
  loadState,
  saveState,
} from "./runtime.ts";
import { yinzCommand } from "./yinz_agent.ts";

export const CloseoutArgsSchema = z.object({
  decision: z.enum(["accept", "decline"]).optional(),
  request: z.string().optional(),
  paneRef: z.string().min(1).optional(),
  handoffId: z.uuid().optional(), // Accepted by older launchers.
  bind: z.never().optional(), // A legacy binding-only call did not request deletion.
}).strip();

export function closeoutPresentation(state: LifecycleState) {
  const cleanup = state.closeout!;
  if (cleanup.decision === "declined") return "Cleanup declined.";
  return cleanup.failure?.message ??
    `Worktree and branch cleanup: ${cleanup.git}. Requesting pane: ${cleanup.pane}.`;
}

async function closePane(ref: string, signal: AbortSignal | undefined) {
  const env = { YINZ_PANE_REF: ref };
  const context = await yinzCommand(
    ["action", "context"],
    undefined,
    signal,
    env,
  );
  if (context.code) {
    throw new Error(context.stderr || "Cannot resolve requesting pane");
  }
  const caller = z.object({
    session: z.string().min(1),
    pane: z.object({ pane_id: z.number().int().nonnegative() }),
  }).parse(JSON.parse(context.stdout));
  const result = await yinzCommand(
    [
      "--session",
      caller.session,
      "action",
      "close-pane",
      "--pane-id",
      `terminal_${caller.pane.pane_id}`,
    ],
    undefined,
    signal,
    env,
  );
  if (result.code) {
    throw new Error(result.stderr || "Cannot close requesting pane");
  }
}

export async function closeout(
  context: Context,
  args: z.infer<typeof CloseoutArgsSchema>,
  resume = false,
  deps = { git: gitOperation, closePane },
) {
  const state = await loadState(context);
  const receipt = state.receipt;
  const worktree = receipt?.worktree ?? state.implementation?.worktree;
  const branch = receipt?.branch ?? state.implementation?.branch;
  const head = receipt?.mergedCommit ?? state.implementation?.head;
  if (!worktree || !branch || !head) {
    throw new Error(
      "Closeout requires a recorded issue commit merged into local main",
    );
  }
  let cleanup = state.closeout;
  if (resume && cleanup?.decision !== "accepted") return { dataHandles: [] };
  if (
    !cleanup || cleanup.issueDigest !== state.issue.digest ||
    (receipt && cleanup.attemptId !== receipt.attemptId) ||
    cleanup.target.branch !== branch ||
    cleanup.target.worktree !== worktree || cleanup.target.head !== head
  ) {
    if (resume) {
      throw new Error(
        "The saved closeout belongs to a different implementation",
      );
    }
    if (cleanup) (state.closeoutHistory ??= []).push(cleanup);
    const id = crypto.randomUUID();
    cleanup = state.closeout = {
      id,
      offerId: id,
      issueDigest: state.issue.digest,
      attemptId: receipt?.attemptId ?? id,
      target: { worktree, branch, head },
      decision: "offered",
      git: "pending",
      pane: "pending",
    };
  }
  if (args.decision === "decline") {
    cleanup.decision = "declined";
    cleanup.request = args.request;
    return saveState(context, "decline_closeout", state);
  }
  if (
    cleanup.git === "complete" && ["absent", "closed"].includes(cleanup.pane) &&
    (resume || (args.paneRef && cleanup.paneRef === args.paneRef))
  ) {
    return { dataHandles: [] };
  }
  if (!resume) {
    cleanup.paneRef = args.paneRef;
    cleanup.pane = "pending";
    cleanup.request = args.request ?? "closeout";
  }
  cleanup.authorizedRequest = cleanup.request ?? "closeout";
  cleanup.decision = "accepted";
  cleanup.rollbackId = state.rollbackId;
  delete cleanup.failure;
  await saveState(context, "accept_closeout", state);

  try {
    if (cleanup.git !== "complete") {
      const result = CloseoutGitResultSchema.parse(
        await deps.git(context, {
          action: "closeout-cleanup",
          cleanupId: cleanup.id,
          issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
          issueDigest: cleanup.issueDigest,
          attemptId: cleanup.attemptId,
          implementation: { worktree, branch, head },
        }),
      );
      if (
        result.cleanupId !== cleanup.id || result.worktree !== "removed" ||
        result.branch !== "removed" ||
        result.target.worktree !== worktree ||
        result.target.branch !== branch
      ) {
        throw new Error(
          "Git cleanup did not confirm removal of the issue worktree and branch",
        );
      }
      cleanup.gitResult = result;
      cleanup.git = "complete";
    }
    cleanup.pane = "unknown";
    await saveState(context, "closeout_pane_intent", state);
    if (!cleanup.paneRef) {
      throw new Error(
        "Missing YINZ_PANE_REF. Run closeout from the pane to close.",
      );
    }
    await deps.closePane(cleanup.paneRef, context.signal);
    cleanup.pane = "closed";
  } catch (error) {
    if (error instanceof GitOperationError) {
      const progress = z.object({ closeout: CloseoutGitResultSchema })
        .safeParse(error.result);
      if (progress.success && progress.data.closeout.cleanupId === cleanup.id) {
        cleanup.gitResult = progress.data.closeout;
      }
    }
    const stage = cleanup.git === "complete" ? "pane" : "git";
    cleanup.failure = {
      stage,
      message: `${
        stage === "pane" ? "Git cleanup complete. Pane close" : "Git cleanup"
      } failed: ${error}`,
    };
    await saveState(context, "closeout_failed", state);
    throw new Error(cleanup.failure.message, { cause: error });
  }
  return saveState(context, "closeout_complete", state);
}
