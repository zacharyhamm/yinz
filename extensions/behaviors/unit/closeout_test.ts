import { closeout } from "../_lib/issue_closeout.ts";
import { type LifecycleState, StateSchema } from "../_lib/lifecycle.ts";
import { type Context, GitOperationError } from "../_lib/runtime.ts";

function assert(value: unknown, message = "Assertion failed"): asserts value {
  if (!value) throw new Error(message);
}
function equal(a: unknown, b: unknown) {
  assert(
    JSON.stringify(a) === JSON.stringify(b),
    `${JSON.stringify(a)} != ${JSON.stringify(b)}`,
  );
}
async function rejects(fn: () => unknown, contains: string) {
  try {
    await fn();
  } catch (error) {
    assert(String(error).includes(contains), String(error));
    return;
  }
  throw new Error(`Expected ${contains}`);
}
const attemptId = "a11e72b8-2904-4c92-9abc-b3eb6a2f78af";
const head = "a".repeat(40);
function fixture() {
  const target = {
    worktree: "/tmp",
    branch: "issue-7",
    head,
    gitDir: "/control/.git/worktrees/issue-7",
    branchIdentity: "f".repeat(64),
    directoryIdentity: { device: "1", inode: "2" },
    registrationIdentity: { device: "1", inode: "3" },
    linkIdentity: { device: "1", inode: "4" },
    gitLink: "gitdir: /control/.git/worktrees/issue-7\n",
    owner: { issueKey: "yinz/7", worktree: "/tmp", branch: "issue-7" },
  };
  const receipt = {
    attemptId,
    originalCommit: head,
    rebasedCommit: head,
    baseCommit: "b".repeat(40),
    mergedCommit: head,
    worktree: "/tmp",
    branch: "issue-7",
    ciStatus: "passed" as const,
    mergedAt: "2026-11-09T12:00:00.000Z",
  };
  const initial: LifecycleState = {
    issue: {
      workspace: "yinz",
      itemId: 7,
      text: "Closeout",
      note: "",
      digest: "d".repeat(64),
    },
    phase: "merged",
    planVersion: 0,
    workerWorktree: "/tmp",
    receipt,
  };
  const resources = new Map<string, unknown>([["state", initial]]);
  const events: string[] = [];
  const context: Context = {
    repoDir: "/control",
    modelId: "fixture",
    definition: { name: "issue-yinz-7" },
    globalArgs: { workspace: "yinz", itemId: 7 },
    signal: new AbortController().signal,
    logger: { info() {} },
    readResource: (name) =>
      Promise.resolve(structuredClone(resources.get(name) ?? null)),
    writeResource: (_spec, name, value) => {
      events.push(`write:${name.startsWith("event-") ? value.action : name}`);
      resources.set(name, structuredClone(value));
      return Promise.resolve({ name });
    },
    createFileWriter: () => ({
      writeStream: () => {
        throw new Error("No log expected");
      },
    }),
  };
  const deps = {
    git: (_context: unknown, args: Record<string, unknown>) => {
      if (args.action === "bootstrap-fence") return Promise.resolve({});
      equal(args.action, "closeout-cleanup");
      events.push("git");
      return Promise.resolve({
        cleanupId: args.cleanupId,
        target,
        worktree: "removed",
        branch: "removed",
      });
    },
    closePane: (ref: string) => {
      events.push(ref);
      return Promise.resolve();
    },
  };
  return {
    context,
    deps,
    events,
    resources,
    state: () => StateSchema.parse(resources.get("state")),
  };
}

Deno.test("closeout uses the requesting reference after merge while Agenda completion is pending", async () => {
  const h = fixture();
  await closeout(h.context, { paneRef: "requesting-pane" }, false, h.deps);
  equal(h.state().phase, "merged");
  equal(h.state().closeout?.pane, "closed");
  assert(h.events.indexOf("git") < h.events.indexOf("requesting-pane"));
  await closeout(h.context, {}, true, h.deps);
  equal(h.events.filter((e) => e === "git").length, 1);
});

Deno.test("a fresh request after Git cleanup closes the pane requesting it", async () => {
  const h = fixture();
  await closeout(h.context, { paneRef: "pane-a" }, false, h.deps);
  await closeout(h.context, { paneRef: "pane-b" }, false, h.deps);
  equal(h.events.filter((e) => e === "git").length, 1);
  equal(h.events.filter((e) => e.startsWith("pane-")), ["pane-a", "pane-b"]);
});

Deno.test("resume retries only the saved requesting pane after a close failure", async () => {
  const h = fixture();
  await rejects(
    () =>
      closeout(h.context, { paneRef: "requesting-pane" }, false, {
        ...h.deps,
        closePane: () => Promise.reject(new Error("unavailable")),
      }),
    "unavailable",
  );
  await closeout(h.context, {}, true, h.deps);
  equal(h.events.filter((e) => e === "git").length, 1);
  equal(h.state().closeout?.paneRef, "requesting-pane");
  assert(h.events.includes("requesting-pane"));
});

Deno.test("missing pane reference leaves only pane closure pending", async () => {
  const h = fixture();
  await rejects(
    () => closeout(h.context, {}, false, h.deps),
    "Missing YINZ_PANE_REF",
  );
  await closeout(h.context, { paneRef: "new-request" }, false, h.deps);
  equal(h.events.filter((e) => e === "git").length, 1);
  assert(h.events.includes("new-request"));
});

Deno.test("partial and unconfirmed Git failures keep cleanup authorized for resume", async () => {
  for (const partial of [false, true]) {
    const h = fixture();
    await rejects(
      () =>
        closeout(h.context, { paneRef: "requesting-pane" }, false, {
          ...h.deps,
          git: async (context, args) => {
            const result = await h.deps.git(context, args);
            if (args.action === "bootstrap-fence") return result;
            throw new GitOperationError(
              "removal interrupted",
              partial
                ? {
                  closeout: {
                    ...result,
                    worktree: "removing",
                    branch: "pending",
                  },
                }
                : {},
            );
          },
        }),
      "removal interrupted",
    );
    const cleanup = h.state().closeout!;
    assert(cleanup.authorizedRequest);
    equal(cleanup.gitResult?.worktree, partial ? "removing" : undefined);
    assert(!h.events.includes("requesting-pane"));
    await closeout(h.context, {}, true, h.deps);
    equal(h.state().closeout?.pane, "closed");
  }
});

Deno.test("legacy Git progress survives a new requesting pane", async () => {
  const h = fixture();
  await closeout(h.context, { paneRef: "old-pane" }, false, h.deps);
  const legacy = h.state();
  const cleanup = legacy.closeout!;
  delete cleanup.paneRef;
  cleanup.pane = "unknown";
  cleanup.origin = {
    session: "original",
    paneId: "terminal_0",
    server_instance: "old",
    provider: "codex",
    conversation: "old",
  };
  h.resources.set("state", legacy);
  await closeout(h.context, { paneRef: "new-pane" }, false, h.deps);
  equal(h.state().closeout?.id, cleanup.id);
  equal(h.events.filter((e) => e === "git").length, 1);
  assert(h.events.includes("new-pane"));
});

Deno.test("an unmerged issue retains both resources and pane", async () => {
  const h = fixture();
  const state = h.state();
  delete state.receipt;
  h.resources.set("state", state);
  await rejects(
    () => closeout(h.context, { paneRef: "request" }, false, h.deps),
    "merged",
  );
  equal(h.events, []);
});
