/** Local process and ownership boundary for the Yinz development lifecycle. */
import { bootstrapPinPath, openBootstrap } from "./bootstrap_dispatch.ts";
import { handoffMatchesState } from "./handoff_next.ts";
import { join } from "node:path";
import { z } from "npm:zod@4.6.7";
import {
  agendaCommand,
  type AgendaWorkStatus,
  BootstrapPin,
  FocusedGateFields,
  focusedMergeInput,
  type LifecycleState,
  type MergeFailure,
  MergeFailureSchema,
  PassedFocusedGateSchema,
  ReceiptSchema,
  setAgendaWorkStatus,
  StateSchema,
} from "./lifecycle.ts";

export const GlobalArgsSchema = z.object({
  workspace: z.string().regex(/^[a-z0-9][a-z0-9_-]{0,63}$/),
  itemId: z.number().int().positive().safe(),
}).strict();

export type Handle = { name: string };
/** Swamp rejects repeated output names; keep the last handle written for each. */
export function uniqueHandles<T extends Handle>(handles: T[]): T[] {
  return [...new Map(handles.map((handle) => [handle.name, handle])).values()];
}
export interface Context {
  repoDir: string;
  modelId: string;
  definition: { name: string };
  globalArgs: z.infer<typeof GlobalArgsSchema>;
  signal: AbortSignal;
  logger: {
    info: (message: string, values: Record<string, unknown>) => void;
  };
  readResource: (name: string) => Promise<unknown>;
  writeResource: (
    spec: string,
    name: string,
    value: Record<string, unknown>,
  ) => Promise<Handle>;
  createFileWriter: (spec: string, name: string) => {
    writeStream: (stream: ReadableStream<Uint8Array>) => Promise<Handle>;
  };
}

/** Direct submission requires independent writers while the controller waits. */
export async function submissionPreflight(context: Context) {
  const result = await new Deno.Command("swamp", {
    args: [
      "datastore",
      "status",
      "--repo-dir",
      context.repoDir,
      "--json",
      "--no-telemetry",
    ],
    env: {
      SWAMP_NO_INBOX_NOTICE: "1",
      SWAMP_SERVE_URL: "",
      SWAMP_SERVER_URL: "",
    },
    stdin: "null",
    stdout: "piped",
    stderr: "piped",
    signal: context.signal,
  }).output();
  if (!result.success) {
    throw new Error(
      `Cannot preflight Swamp submission access: ${
        new TextDecoder().decode(result.stderr)
      }`,
    );
  }
  assertSubmissionBackend(JSON.parse(new TextDecoder().decode(result.stdout)));
}

export function assertSubmissionBackend(raw: unknown) {
  const backend = z.object({
    type: z.string(),
    healthy: z.boolean(),
    format: z.number().optional(),
  }).parse(raw);
  if (
    !backend.healthy || backend.type !== "filesystem" ||
    (backend.format !== undefined && backend.format !== 2)
  ) {
    throw new Error(
      "Typed worker submission requires a healthy local format-2 filesystem Swamp datastore; solo format-3 holds a writer lease across the waiting controller. No worker was launched",
    );
  }
}

export const EventSchema = z.object({
  action: z.string().min(1),
  at: z.iso.datetime(),
  state: StateSchema,
}).strict();

export const InspectionSchema = z.object({
  commonDir: z.string().min(1),
  worktree: z.string().min(1),
  branch: z.string(),
  head: z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/),
  main: z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/),
  clean: z.boolean(),
});

const Commit = z.string().regex(/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/);
const CiCommand = z.tuple([
  z.literal("cargo"),
  z.literal("x"),
  z.literal("ci"),
  z.literal("check"),
]);
// Merge-gate details from git_ops.py; receipts written before them omit them.
const GateDetails = {
  log: z.string().min(1).optional(),
  exitCode: z.number().int().nullable().optional(),
  phases: z.array(z.object({
    name: z.string().min(1),
    status: z.enum(["passed", "failed"]),
  })).optional(),
  failedTests: z.array(z.string().min(1)).optional(),
  failedTestsTruncated: z.number().int().positive().optional(),
  summary: z.string().optional(),
};
const GitPreviousAttemptSchema = z.object({
  attemptId: z.uuid(),
  failure: z.string().nullable().optional(),
  ci: z.object({ summary: z.string().optional(), log: z.string().optional() })
    .loose().optional(),
}).loose();
const GitAttemptFields = {
  attemptId: z.uuid(),
  issueKey: z.string(),
  issueDigest: z.string(),
  worktree: z.string(),
  branch: z.string(),
  originalCommit: Commit,
  previousAttempts: z.array(GitPreviousAttemptSchema).optional(),
};
const FullCiFields = {
  mode: z.undefined().optional(),
  command: CiCommand,
  request: z.string().optional(),
  ...GateDetails,
};
export const GitReceiptSchema = z.object({
  ...GitAttemptFields,
  status: z.literal("merged"),
  baseCommit: Commit,
  rebasedCommit: Commit,
  mergedCommit: Commit,
  mergedAt: z.string(),
  bootstrapPin: BootstrapPin.optional(),
  ci: z.union([
    z.object({ ...FullCiFields, status: z.enum(["passed", "skipped"]) }),
    PassedFocusedGateSchema,
  ]),
});
export const GitFailedReceiptSchema = z.object({
  ...GitAttemptFields,
  status: z.literal("failed"),
  failure: z.string().min(1),
  timestamp: z.string(),
  rebasedCommit: Commit.nullable().optional(),
  ci: z.union([
    z.object({ ...FullCiFields, status: z.string().min(1) }),
    z.object({
      ...FocusedGateFields,
      ...GateDetails,
      status: z.enum(["not_run", "failed"]),
    }),
  ]),
});

/** The Swamp file that holds the helper's output for one merge attempt. */
export function mergeLogName(attemptId: string) {
  return `merge-log-${attemptId}`;
}

function assertIssue(
  receipt: { issueKey: string; issueDigest: string },
  state: LifecycleState,
) {
  if (
    receipt.issueKey !== `${state.issue.workspace}/${state.issue.itemId}` ||
    receipt.issueDigest !== state.issue.digest
  ) {
    throw new Error(
      "Merge receipt belongs to a different issue or description",
    );
  }
}

async function sha256(text: string): Promise<string> {
  const hash = await crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(text),
  );
  return Array.from(
    new Uint8Array(hash),
    (byte) => byte.toString(16).padStart(2, "0"),
  ).join("");
}

export async function issueName(
  workspace: string,
  itemId: number,
): Promise<string> {
  const name = `issue-${workspace}-${itemId}`;
  return name.length <= 64
    ? name
    : `issue-${(await sha256(workspace)).slice(0, 24)}-${itemId}`;
}

/** Preserve structured helper evidence when a command fails after a destructive step. */
export class GitOperationError extends Error {
  constructor(message: string, readonly result: unknown) {
    super(message);
  }
}

const bootstraps = new WeakMap<
  object,
  Awaited<ReturnType<typeof openBootstrap>>
>();

export function bootstrapSession(context: object) {
  return bootstraps.get(context);
}

export function requireBootstrap(context: Context, pin: string | undefined) {
  if (bootstrapSession(context)?.pin !== pin) {
    throw new Error(
      "Scoped verification and receipts require their matching pinned dispatch",
    );
  }
}

export async function requireUnfenced(
  context: Context,
  state: LifecycleState,
  run = gitOperation,
) {
  await run(context, {
    action: "bootstrap-fence",
    issueKey: `${state.issue.workspace}/${state.issue.itemId}`,
    implementation: state.implementation,
    attemptId: state.attempt?.id ?? state.receipt?.attemptId,
  });
}

/** Keep the Python supervisor alive until it has stopped and reaped its commands. */
export async function gitOperation(
  context: Pick<Context, "repoDir" | "signal" | "createFileWriter">,
  request: Record<string, unknown>,
  logName?: string,
  logSpec = "command-log",
): Promise<unknown> {
  context.signal.throwIfAborted();
  const bootstrap = bootstrapSession(context);
  if (bootstrap) {
    const result = await bootstrap.request(request);
    const logged = z.object({ bootstrapLog: z.string() }).safeParse(result);
    if (logName && logged.success) {
      const file = await Deno.open(logged.data.bootstrapLog, { read: true });
      await context.createFileWriter(logSpec, logName).writeStream(
        file.readable,
      );
    }
    return result;
  }
  if (bootstrapPinPath()) {
    throw new Error("Guarded Git requires a live issue dispatch");
  }
  const child = new Deno.Command("python3", {
    args: [join(context.repoDir, "scripts", "issue_lifecycle", "git_ops.py")],
    cwd: context.repoDir,
    stdin: "piped",
    stdout: "piped",
    stderr: "piped",
  }).spawn();
  const abort = () => {
    try {
      child.kill("SIGTERM");
    } catch (error) {
      if (
        !(error instanceof Deno.errors.NotFound) &&
        !(error instanceof TypeError &&
          error.message.includes("already terminated"))
      ) throw error;
    }
  };
  context.signal.addEventListener("abort", abort, { once: true });
  if (context.signal.aborted) abort();
  // Install rejection handlers immediately. A failed datastore log writer must
  // stop the supervisor, rather than leave it mutating Git after we return.
  const output = new Response(child.stdout).text();
  const errors = Promise.resolve().then<string | Handle>(() =>
    logName
      ? context.createFileWriter(logSpec, logName).writeStream(
        child.stderr,
      )
      : new Response(child.stderr).text()
  );
  const statusPromise = child.status;
  const settled = Promise.allSettled([statusPromise, output, errors]);
  try {
    const input = child.stdin.getWriter();
    await input.write(
      new TextEncoder().encode(
        JSON.stringify({ repoPath: context.repoDir, ...request }),
      ),
    );
    await input.close();
    const [status, text, diagnostics] = await Promise.all([
      statusPromise,
      output,
      errors,
    ]);
    let result: unknown;
    try {
      result = JSON.parse(text);
    } catch (cause) {
      throw new Error(
        `Git helper returned invalid JSON (exit ${status.code})`,
        { cause },
      );
    }
    if (!status.success) {
      const failure = z.object({ error: z.string() }).safeParse(result);
      throw new GitOperationError(
        failure.success
          ? failure.data.error
          : `Git helper exited ${status.code}: ${
            typeof diagnostics === "string" ? diagnostics : logName
          }`,
        result,
      );
    }
    context.signal.throwIfAborted();
    return result;
  } catch (error) {
    abort();
    if (!child.stderr.locked) await child.stderr.cancel().catch(() => {});
    await settled;
    throw error;
  } finally {
    context.signal.removeEventListener("abort", abort);
  }
}

export async function inspect(
  context: Pick<Context, "repoDir" | "signal" | "createFileWriter">,
  worktree?: string,
) {
  return InspectionSchema.parse(
    await gitOperation(context, {
      action: "inspect",
      ...(worktree ? { worktree } : {}),
    }),
  );
}

const OwnerSchema = z.object({
  control: z.string(),
  modelId: z.string(),
  issueKey: z.string(),
  agendaData: z.string(),
}).strict();

async function lockIssue(lock: Deno.FsFile, signal: AbortSignal) {
  while (true) {
    signal.throwIfAborted();
    if (await lock.tryLock(true)) return;
    await new Promise<void>((resolve, reject) => {
      const abort = () => {
        clearTimeout(timer);
        reject(signal.reason);
      };
      const timer = setTimeout(() => {
        signal.removeEventListener("abort", abort);
        resolve();
      }, 100);
      signal.addEventListener("abort", abort, { once: true });
      if (signal.aborted) abort();
    });
  }
}

/** Bind one Agenda issue to one control checkout and hold a nonexpiring issue lock. */
export async function withIssue<T>(
  context: Context,
  work: () => Promise<T>,
): Promise<T> {
  const bootstrap = bootstrapPinPath()
    ? await openBootstrap(context)
    : undefined;
  if (bootstrap) bootstraps.set(context, bootstrap);
  try {
    return await issueOperation(context, work);
  } finally {
    if (bootstrap) {
      bootstraps.delete(context);
      await bootstrap.close();
    }
  }
}

async function issueOperation<T>(
  context: Context,
  work: () => Promise<T>,
): Promise<T> {
  const args = GlobalArgsSchema.parse(context.globalArgs);
  await gitOperation(context, {
    action: "agenda-workspace",
    expectedWorkspace: args.workspace,
  });
  const expectedName = await issueName(args.workspace, args.itemId);
  if (context.definition.name !== expectedName) {
    throw new Error(`Use behavior ${expectedName} for this Agenda issue`);
  }
  const repo = await inspect(context);
  const key = `${args.workspace}/${args.itemId}`;
  const directory = join(repo.commonDir, "yinz-lifecycle", "issues");
  await Deno.mkdir(directory, { recursive: true });
  const stem = join(directory, await sha256(key));
  // The pinned waiter holds the legacy lock until its children are reaped.
  const lock = bootstrapSession(context) ? undefined : await Deno.open(
    `${stem}.lock`,
    { create: true, write: true },
  );
  try {
    if (lock) await lockIssue(lock, context.signal);
    context.signal.throwIfAborted();
    const home = Deno.env.get("HOME");
    const xdg = Deno.env.get("XDG_DATA_HOME");
    const agendaData = xdg?.startsWith("/")
      ? xdg
      : home?.startsWith("/")
      ? join(home, ".local", "share")
      : undefined;
    if (!agendaData) {
      throw new Error("Agenda requires an absolute HOME or XDG_DATA_HOME");
    }
    const owner = {
      control: await Deno.realPath(context.repoDir),
      modelId: context.modelId,
      issueKey: key,
      agendaData: await Deno.realPath(agendaData),
    };
    let existing: z.infer<typeof OwnerSchema> | undefined;
    try {
      existing = OwnerSchema.parse(
        JSON.parse(await Deno.readTextFile(`${stem}.json`)),
      );
    } catch (error) {
      if (!(error instanceof Deno.errors.NotFound)) throw error;
    }
    if (
      existing &&
      Object.keys(owner).some((key) =>
        owner[key as keyof typeof owner] !==
          existing![key as keyof typeof owner]
      )
    ) {
      throw new Error(
        `This issue already belongs to control checkout ${existing.control}, behavior ${existing.modelId}; resume there with its original Agenda data directory`,
      );
    }
    if (!existing) {
      const temporary = `${stem}.${crypto.randomUUID()}.tmp`;
      await Deno.writeTextFile(temporary, JSON.stringify(owner));
      await Deno.rename(temporary, `${stem}.json`);
    }
    const result = await work();
    try {
      if (!bootstrapSession(context)) await reconcileAgendaStatus(context);
    } catch (error) {
      context.logger.info(
        "Could not derive Agenda status: {error}. The next lifecycle action will retry.",
        { error: String(error) },
      );
    }
    return result;
  } finally {
    lock?.close();
  }
}

/** Status is a projection. A delivery failure must preserve the controller result. */
export async function reportAgendaStatus(
  context: Context,
  status: AgendaWorkStatus,
  mode: "work" | "reconcile" | "cleanup" = "work",
) {
  try {
    const deadline = AbortSignal.timeout(2000);
    const signal = mode === "cleanup"
      ? deadline
      : AbortSignal.any([context.signal, deadline]);
    await setAgendaWorkStatus(
      context.globalArgs.workspace,
      context.globalArgs.itemId,
      status,
      (args) => agendaCommand(args, signal),
      { respectBlockers: mode === "reconcile" },
    );
  } catch (error) {
    context.logger.info(
      "Could not sync Agenda status to {status}: {error}. The next lifecycle action will retry.",
      {
        status,
        error: String(error),
      },
    );
  }
}

const TaskProgress = z.object({
  status: z.string(),
  cleanup: z.string().optional(),
  lastError: z.string().optional(),
});

export function unresolvedAgentTask(task: z.infer<typeof TaskProgress>) {
  if (task.status === "completed") return task.cleanup === "pending";
  return task.status !== "discarded" && task.status !== "superseded";
}

async function unresolvedWorkerFailure(context: Context) {
  const task = TaskProgress.nullish().parse(
    await context.readResource("agent-task"),
  );
  return task != null && task.lastError !== undefined &&
    unresolvedAgentTask(task);
}

const RecoveryTarget = z.object({
  id: z.uuid(),
  next: z.object({ phase: StateSchema.shape.phase }),
}).nullish();

/** Older summarize rollbacks recorded their target only in the recovery resource. */
export async function needsCorrectedOutcome(
  state: LifecycleState,
  readRecovery: () => unknown,
) {
  if (state.phase !== "merged") return false;
  if (state.outcomeRollback) return true;
  if (!state.rollbackId) return false;
  const recovery = RecoveryTarget.parse(await readRecovery());
  return recovery?.id === state.rollbackId && recovery.next.phase === "merged";
}

/** Called under the issue lock after a successful controller operation. */
export async function reconcileAgendaStatus(
  context: Context,
  report = reportAgendaStatus,
) {
  const raw = await context.readResource("state");
  if (raw == null) return;
  const state = StateSchema.parse(raw);
  if (state.phase === "done") return;
  const handoff = z.object({
    status: z.string(),
    decision: z.string(),
    state: z.unknown().optional(),
    stateDigest: z.string().optional(),
  }).nullish().parse(await context.readResource("handoff"));
  // A fresh integrate handoff can proceed on its saved authorization. An
  // interrupted attempt needs inspection before the controller can resume.
  const waiting =
    handoff?.status === "current" && handoffMatchesState(handoff, state)
      ? handoff.decision !== "integrate" || !!state.attempt
      : await needsCorrectedOutcome(
        state,
        () => context.readResource("recovery"),
      ) ||
        (state.phase === "ready" && !!state.attempt) ||
        (state.phase === "implementing" &&
          state.verification?.status === "failed") ||
        await unresolvedWorkerFailure(context);
  await report(context, waiting ? "waiting" : "in-progress", "reconcile");
}

export async function loadState(context: Context): Promise<LifecycleState> {
  const state = StateSchema.parse(await context.readResource("state"));
  if (
    state.issue.workspace !== context.globalArgs.workspace ||
    state.issue.itemId !== context.globalArgs.itemId
  ) {
    throw new Error("Behavior identity does not match its stored Agenda issue");
  }
  return state;
}

export async function bootstrapStateDigest(state: LifecycleState) {
  return await sha256(JSON.stringify(StateSchema.parse(state)));
}

export async function confirmBootstrapState(
  context: Context,
  action: string,
  state: LifecycleState,
) {
  const receipt = state.receipt;
  if (!receipt?.bootstrapPin) return;
  requireBootstrap(context, receipt.bootstrapPin);
  const challenge = crypto.randomUUID();
  const result = await gitOperation(context, {
    action: "bootstrap-confirm",
    transition: action,
    attemptId: receipt.attemptId,
    candidate: receipt.mergedCommit,
    issueDigest: state.issue.digest,
    payload: await bootstrapStateDigest(state),
    challenge,
  });
  if (
    z.object({ challenge: z.string() }).parse(result).challenge !== challenge
  ) {
    throw new Error("Guarded waiter did not confirm the state write challenge");
  }
  context.signal.throwIfAborted();
}

export async function saveState(
  context: Context,
  action: string,
  value: LifecycleState,
  eventName = `event-${crypto.randomUUID()}`,
): Promise<{ dataHandles: Handle[] }> {
  const state = StateSchema.parse(value);
  const guarded = state.receipt?.bootstrapPin &&
    ["merged", "reconcile_merge", "done", "file_follow_up"].includes(action);
  if (guarded && action === "reconcile_merge") action = "merged";
  if (guarded && (action === "merged" || action === "done")) {
    eventName = `event-bootstrap-${state.receipt!.attemptId}-${action}`;
  }
  const confirm = () =>
    guarded ? confirmBootstrapState(context, action, state) : undefined;
  await invalidateHandoff(context, confirm);
  const event = EventSchema.parse({
    action,
    at: new Date().toISOString(),
    state,
  });
  const existing = await context.readResource(eventName);
  if (existing != null) {
    const saved = EventSchema.parse(existing);
    if (
      saved.action !== action ||
      JSON.stringify(saved.state) !== JSON.stringify(state)
    ) {
      throw new Error(
        "Stable lifecycle event identity conflicts with its saved transition",
      );
    }
  }
  await confirm();
  const eventHandle = existing == null
    ? await context.writeResource("event", eventName, event)
    : undefined;
  await confirm();
  const stateHandle = await context.writeResource("state", "state", state);
  context.logger.info("Issue {issue} completed {action}; phase {phase}", {
    issue: context.definition.name,
    action,
    phase: state.phase,
  });
  return {
    dataHandles: eventHandle ? [eventHandle, stateHandle] : [stateHandle],
  };
}

/** Old handoffs remain evidence, but cannot authorize a superseding attempt. */
export async function invalidateHandoff(
  context: Context,
  confirm?: () => Promise<void> | undefined,
) {
  const raw = await context.readResource("handoff");
  if (raw != null) {
    const handoff = z.object({ status: z.string() }).loose().parse(raw);
    if (handoff.status === "current") {
      if (confirm) await confirm();
      await context.writeResource("handoff", "handoff", {
        ...handoff,
        status: "invalidated",
      });
    }
  }
}

export function normalizeReceipt(raw: unknown, state: LifecycleState) {
  const receipt = GitReceiptSchema.parse(raw);
  assertIssue(receipt, state);
  const previous = receipt.previousAttempts?.map((attempt) => ({
    attemptId: attempt.attemptId,
    summary: attempt.ci?.summary?.trim() || attempt.failure?.trim() ||
      "failed",
    ...(attempt.ci?.log ? { log: attempt.ci.log } : {}),
  }));
  const normalized = ReceiptSchema.parse({
    attemptId: receipt.attemptId,
    originalCommit: receipt.originalCommit,
    rebasedCommit: receipt.rebasedCommit,
    baseCommit: receipt.baseCommit,
    mergedCommit: receipt.mergedCommit,
    worktree: receipt.worktree,
    branch: receipt.branch,
    ciStatus: receipt.ci.status,
    ...(receipt.ci.mode === "focused"
      ? { focusedGate: receipt.ci }
      : receipt.ci.request
      ? { skipCiRequest: receipt.ci.request }
      : {}),
    mergedAt: new Date(receipt.mergedAt).toISOString(),
    ...(receipt.bootstrapPin ? { bootstrapPin: receipt.bootstrapPin } : {}),
    ...(previous?.length ? { previousAttempts: previous } : {}),
  });
  if (
    state.receipt &&
    JSON.stringify(normalized) !==
      JSON.stringify(ReceiptSchema.parse(state.receipt))
  ) {
    throw new Error("Git receipt no longer matches the recorded merge receipt");
  }
  return normalized;
}

/** Bind a failed Git receipt to the active attempt and keep its gate evidence. */
export function normalizeFailure(
  raw: unknown,
  state: LifecycleState,
): MergeFailure {
  const receipt = GitFailedReceiptSchema.parse(raw);
  assertIssue(receipt, state);
  if (
    !state.attempt || receipt.attemptId !== state.attempt.id ||
    receipt.originalCommit !== state.attempt.originalHead ||
    receipt.worktree !== state.implementation?.worktree ||
    receipt.branch !== state.implementation?.branch
  ) {
    throw new Error(
      "Failed merge receipt must match the active attempt and implementation",
    );
  }
  const { ci } = receipt;
  const focused = focusedMergeInput(state, state.attempt);
  if (
    (ci.mode === "focused") !== Boolean(focused) ||
    (ci.mode === "focused" && (ci.verificationId !== focused?.verificationId ||
      ci.request !== focused.request ||
      JSON.stringify(ci.checks) !== JSON.stringify(focused.checks)))
  ) {
    throw new Error(
      "Focused merge failure must match the attempt's approved verification",
    );
  }
  return MergeFailureSchema.parse({
    attemptId: receipt.attemptId,
    at: new Date(receipt.timestamp).toISOString(),
    originalCommit: receipt.originalCommit,
    ...(ci.mode === "focused" && receipt.rebasedCommit
      ? { rebasedCommit: receipt.rebasedCommit }
      : {}),
    summary: ci.summary?.trim() || receipt.failure,
    failure: receipt.failure,
    ciStatus: ci.status,
    ...(ci.log ? { log: ci.log } : {}),
    logResource: mergeLogName(receipt.attemptId),
    ...(ci.exitCode !== undefined ? { exitCode: ci.exitCode } : {}),
    phases: ci.phases ?? [],
    failedTests: ci.failedTests ?? [],
    ...(ci.failedTestsTruncated
      ? { failedTestsTruncated: ci.failedTestsTruncated }
      : {}),
  });
}
