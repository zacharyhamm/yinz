import { launchReply, launchSupport, receipt } from "./launch_fixtures.ts";
import {
  AgentConfigSchema,
  type AgentContext,
  AgentStateSchema,
  checkWorkerKind,
  cleanupAgent,
  CLOSE_COMPLETED_CORRELATION_REFUSALS,
  CLOSE_COMPLETED_TRANSIENT_REFUSALS,
  type CommandResult,
  completedWorkerProblems,
  confirmFailureAgent,
  confirmStoppedAgent,
  continueAgent,
  type Dependencies,
  EmptySchema,
  hooksReady,
  isRejectedLaunch,
  isTerminalFailure,
  PreflightTransportError,
  promptDigest,
  publishPromptArtifact,
  recoverAgent,
  rejectedLaunchProblems,
  resumeAgent,
  runAgent,
  RunArgsSchema,
  statusAgent,
  terminalFailureProblems,
} from "../_lib/yinz_agent.ts";

function assert(
  condition: unknown,
  message = "Assertion failed",
): asserts condition {
  if (!condition) throw new Error(message);
}
function equal(actual: unknown, expected: unknown): void {
  assert(
    JSON.stringify(actual) === JSON.stringify(expected),
    `${JSON.stringify(actual)} != ${JSON.stringify(expected)}`,
  );
}
async function rejects(
  fn: () => Promise<unknown>,
  text: string,
): Promise<void> {
  try {
    await fn();
  } catch (error) {
    assert(
      error instanceof Error && error.message.includes(text),
      String(error),
    );
    return;
  }
  throw new Error(`Expected rejection containing ${text}`);
}
function agent(conversation = "conversation-1", kind = "claude") {
  return {
    pane_id: "terminal_7",
    session: "dev",
    agent: { kind, session_id: conversation || null, state: "idle" },
    cwd: "/work/issue",
    ready: true,
    status_available: true,
    prompt_supported: true,
  };
}
function ready(conversation = "conversation-1", kind = "claude") {
  return { outcome: "ok", agents: [agent(conversation, kind)] };
}
function completed(overrides: Record<string, unknown> = {}) {
  return {
    outcome: "completed",
    agents: ready().agents,
    submission_id: "submission-1",
    message: "Implemented the fix.",
    ...overrides,
  };
}
const spawned = {
  outcome: "ok",
  spawned: { pane_id: "terminal_7", tab_id: 3, cwd: "/work/issue" },
};
const hooks = {
  code: 0,
  stdout:
    "Codex:\nscript: /hooks/script (current)\nuser: /hooks/config - 12 of 12 events wired\n",
  stderr: "",
};
const agyStatus = "status-command: /worker/yinz --agy-status (current)\n";
const agyHooks = { ...hooks, stdout: hooks.stdout + agyStatus };
type Reply = Record<string, unknown> | Record<string, unknown>[] | Error;

function harness(replies: Reply[], overrides: Record<string, unknown> = {}) {
  const records = new Map<string, Record<string, unknown>>();
  const writes: { name: string; value: Record<string, unknown> }[] = [];
  const calls: {
    args: string[];
    stdin?: string;
    signal?: AbortSignal;
    state?: Record<string, unknown>;
  }[] = [];
  const context: AgentContext = {
    globalArgs: AgentConfigSchema.parse({
      session: "dev",
      kind: "claude",
      cwd: "/work/issue",
      ...overrides,
    }),
    readResource: (name) => Promise.resolve(records.get(name) ?? null),
    writeResource: (_spec, name, value) => {
      records.set(name, structuredClone(value));
      writes.push({ name, value: structuredClone(value) });
      return Promise.resolve({ name });
    },
  };
  const dependencies: Dependencies = {
    publishPromptArtifact: () => {
      throw new Error("Unexpected artifact publication for a short prompt");
    },
    now: () => "2026-11-03T12:00:00.000Z",
    id: () => "submission-1",
    realPath: (path) => Promise.resolve(path),
    run: (args, stdin, signal) => {
      if (args[3] === "launch-support") {
        return Promise.resolve({
          code: 0,
          stdout: JSON.stringify(launchSupport),
          stderr: "",
        });
      }
      calls.push({
        args,
        stdin,
        signal,
        state: structuredClone(records.get("state")),
      });
      const reply = replies.shift();
      if (reply instanceof Error) return Promise.reject(reply);
      if (!reply) throw new Error(`Unexpected command: ${args.join(" ")}`);
      if ("code" in reply) {
        const command = reply as CommandResult;
        try {
          command.stdout = JSON.stringify(
            launchReply(args, JSON.parse(command.stdout)),
          );
        } catch { /* Preserve malformed transport fixtures. */ }
        return Promise.resolve(command);
      }
      return Promise.resolve({
        code: 0,
        stdout: JSON.stringify(
          launchReply(args, reply as Record<string, unknown>),
        ),
        stderr: "",
      });
    },
  };
  return { context, dependencies, records, writes, calls, replies };
}

async function withArtifacts(
  test: (directory: string) => Promise<void>,
) {
  const directory = await Deno.realPath(await Deno.makeTempDir());
  try {
    await test(directory);
  } finally {
    await Deno.remove(directory, { recursive: true });
  }
}

function artifactHarness(directory: string, replies: Reply[]) {
  const h = harness(replies, { cwd: directory });
  h.dependencies.realPath = (path) =>
    Promise.resolve(path === "/work/issue" ? directory : path);
  h.dependencies.publishPromptArtifact = publishPromptArtifact;
  return h;
}

Deno.test("delivery threshold uses UTF-8 bytes, including the exact 1 MiB boundary", async () => {
  await withArtifacts(async (directory) => {
    for (
      const [prompt, indirect] of [
        ["a".repeat(1048576), false],
        ["é".repeat(524288), false],
        ["é".repeat(524288) + "\n", true],
        ["😀".repeat(262144) + "x", true],
      ] as const
    ) {
      const h = artifactHarness(directory, [spawned, ready(), completed()]);
      await runAgent({ prompt }, h.context, h.dependencies);
      const delivered = h.calls.find((call) => call.args.includes("prompt"))!;
      const saved = AgentStateSchema.parse(delivered.state);
      equal(saved.prompt, prompt);
      equal(saved.promptDigest, await promptDigest(prompt));
      equal(h.records.get("result")?.promptDigest, saved.promptDigest);
      if (indirect) {
        assert(saved.promptArtifact);
        equal(saved.promptArtifact.submissionId, saved.submissionId);
        equal(saved.promptArtifact.promptDigest, saved.promptDigest);
        equal(await Deno.readTextFile(saved.promptArtifact.path), prompt);
        assert(delivered.stdin!.includes(saved.promptArtifact.path));
        assert(delivered.stdin!.includes(saved.promptDigest));
        assert(delivered.stdin!.includes("verify the SHA-256"));
        assert(new TextEncoder().encode(delivered.stdin).length < 4096);
      } else {
        equal(delivered.stdin, prompt);
        equal(saved.promptArtifact, undefined);
      }
    }
  });
});

Deno.test("artifact publication precedes saved submission intent and preserves exact assignment bytes", async () => {
  await withArtifacts(async (directory) => {
    const prompt = "  Original submission / evidence correlation\r\n" +
      "Requirements, approvals, failure receipts 🦀\n".repeat(30000) + "\n  ";
    const h = artifactHarness(directory, [spawned, ready(), completed()]);
    const write = h.context.writeResource;
    let observed = false;
    h.context.writeResource = async (spec, name, value) => {
      if (name === "state" && value.submissionId) {
        const saved = AgentStateSchema.parse(value);
        assert(saved.promptArtifact);
        equal(await Deno.readTextFile(saved.promptArtifact.path), prompt);
        equal(await promptDigest(prompt), saved.promptArtifact.promptDigest);
        observed = true;
      }
      return write(spec, name, value);
    };
    await runAgent({ prompt }, h.context, h.dependencies);
    assert(observed);
    equal(h.records.get("state")?.prompt, prompt);
  });
});

Deno.test("artifact publication is private, read-only, idempotent and bound to both digest and submission", async () => {
  await withArtifacts(async (directory) => {
    const prompt = "exact\r\n🦀\n  ";
    const digest = await promptDigest(prompt);
    const [first, retry] = await Promise.all([
      publishPromptArtifact(directory, "submission-a", prompt, digest),
      publishPromptArtifact(directory, "submission-a", prompt, digest),
    ]);
    equal(first, retry);
    equal(await Deno.readTextFile(first), prompt);
    equal((await Deno.stat(first)).mode! & 0o777, 0o400);
    equal(
      (await Deno.stat(directory + "/.yinz-agent-prompts")).mode! & 0o777,
      0o700,
    );
    assert(
      first !==
        await publishPromptArtifact(directory, "submission-b", prompt, digest),
    );
    const other = "another assignment";
    assert(
      first !== await publishPromptArtifact(
        directory,
        "submission-a",
        other,
        await promptDigest(other),
      ),
    );
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", other, digest),
      "digest does not match",
    );
    await Deno.chmod(first, 0o600);
    await Deno.writeTextFile(first, "tampered");
    await Deno.chmod(first, 0o400);
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", prompt, digest),
      "collision or tampering",
    );
    equal(await Deno.readTextFile(first), "tampered");
    const entries = Array.fromAsync(
      Deno.readDir(directory + "/.yinz-agent-prompts"),
    );
    assert(
      !(await entries).some((entry) => entry.name.startsWith(".publishing-")),
    );
  });
});

Deno.test("artifact publication refuses symlinks and unsafe permissions without repairing existing paths", async () => {
  await withArtifacts(async (directory) => {
    const prompt = "assignment";
    const digest = await promptDigest(prompt);
    const path = await publishPromptArtifact(
      directory,
      "submission-a",
      prompt,
      digest,
    );
    await Deno.chmod(path, 0o600);
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", prompt, digest),
      "private read-only regular file",
    );
    await Deno.remove(path);
    const outside = directory + "/outside";
    await Deno.writeTextFile(outside, prompt, { mode: 0o400 });
    await Deno.symlink(outside, path);
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", prompt, digest),
      "private read-only regular file",
    );
    const root = directory + "/.yinz-agent-prompts";
    await Deno.remove(root, { recursive: true });
    await Deno.mkdir(root, { mode: 0o755 });
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", prompt, digest),
      "directory must be private",
    );
    await Deno.remove(root);
    const other = directory + "/other";
    await Deno.mkdir(other, { mode: 0o700 });
    await Deno.symlink(other, root);
    await rejects(
      () => publishPromptArtifact(directory, "submission-a", prompt, digest),
      "directory must be private",
    );
  });
});

Deno.test("publication failure cannot expose a submission intent or deliver a prompt", async () => {
  await withArtifacts(async (directory) => {
    const h = artifactHarness(directory, [spawned, ready()]);
    const prompt = "x".repeat(1048577);
    const path = await publishPromptArtifact(
      directory,
      "submission-1",
      prompt,
      await promptDigest(prompt),
    );
    await Deno.chmod(path, 0o600);
    await Deno.writeTextFile(path, "collision");
    await Deno.chmod(path, 0o400);
    await rejects(
      () => runAgent({ prompt }, h.context, h.dependencies),
      "collision or tampering",
    );
    assert(h.writes.every((write) => !write.value.submissionId));
    equal(h.records.get("state")?.phase, "spawned");
    assert(!h.calls.some((call) => call.args.includes("prompt")));
    equal(await Deno.readTextFile(path), "collision");
  });
});

Deno.test("lost oversized delivery acknowledgement resumes only the original submission even if the artifact is removed", async () => {
  await withArtifacts(async (directory) => {
    const prompt = "x".repeat(1048577);
    const h = artifactHarness(directory, [
      spawned,
      ready(),
      new Error("lost acknowledgement"),
    ]);
    await rejects(
      () => runAgent({ prompt }, h.context, h.dependencies),
      "lost acknowledgement",
    );
    const saved = AgentStateSchema.parse(h.records.get("state"));
    await Deno.remove(saved.promptArtifact!.path);
    h.dependencies.publishPromptArtifact = () => {
      throw new Error("must not republish");
    };
    h.replies.push({ outcome: "unknown", submission_id: saved.submissionId });
    await rejects(() => resumeAgent(h.context, h.dependencies), "unknown");
    h.replies.push(completed());
    await resumeAgent(h.context, h.dependencies);
    equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
    equal(
      h.calls.at(-1)!.args[h.calls.at(-1)!.args.indexOf("--submission") + 1],
      saved.submissionId,
    );
    equal(h.records.get("state")?.promptDigest, saved.promptDigest);
    equal(h.records.get("state")?.prompt, prompt);
  });
});

Deno.test("oversized continuation artifacts use the actual turn digest and retain the original contract and history", async () => {
  await withArtifacts(async (directory) => {
    const h = artifactHarness(directory, [spawned, ready(), completed()]);
    await runAgent(
      { prompt: "Original assignment" },
      h.context,
      h.dependencies,
    );
    const original = structuredClone(h.records.get("state"));
    const args = {
      id: "a6da10b0-c980-4b82-b920-000000000001",
      prompt: "é".repeat(524289),
    };
    h.dependencies.id = () => "submission-2";
    h.replies.push(ready(), new Error("lost continuation acknowledgement"));
    await rejects(
      () => continueAgent(args, h.context, h.dependencies),
      "lost continuation acknowledgement",
    );
    const saved = AgentStateSchema.parse(h.records.get("state"));
    equal(saved.prompt, original!.prompt);
    equal(saved.promptDigest, original!.promptDigest);
    equal(saved.continuation?.prompt, args.prompt);
    equal(h.records.get(`turn-${args.id}`), original);
    equal(saved.promptArtifact?.submissionId, "submission-2");
    equal(saved.promptArtifact?.promptDigest, await promptDigest(args.prompt));
    equal(await Deno.readTextFile(saved.promptArtifact!.path), args.prompt);
    assert(h.calls.at(-1)!.stdin!.includes(saved.promptArtifact!.promptDigest));
    h.replies.push(completed({ submission_id: "submission-2" }));
    await continueAgent(args, h.context, h.dependencies);
    equal(h.calls.filter((call) => call.args.includes("prompt")).length, 2);
    equal(h.records.get("result")?.promptDigest, original!.promptDigest);
  });
});

Deno.test("legacy oversized in-flight submissions retain their saved contract and are never retrofitted or resent", async () => {
  const h = harness([{
    outcome: "unknown",
    submission_id: "original-submission",
  }]);
  const prompt = "Original history\n".repeat(70000);
  const saved = AgentStateSchema.parse({
    config: h.context.globalArgs,
    prompt,
    promptDigest: await promptDigest(prompt),
    phase: "submitting",
    paneId: "terminal_7",
    conversationId: "conversation-1",
    submissionId: "original-submission",
    createdAt: h.dependencies.now(),
    updatedAt: h.dependencies.now(),
  });
  h.records.set("state", structuredClone(saved));
  await rejects(() => resumeAgent(h.context, h.dependencies), "unknown");
  const observed = AgentStateSchema.parse(h.records.get("state"));
  equal(observed.prompt, saved.prompt);
  equal(observed.promptDigest, saved.promptDigest);
  equal(observed.submissionId, saved.submissionId);
  equal(observed.promptArtifact, undefined);
  equal(h.calls.length, 1);
  assert(h.calls[0].args.includes("wait"));
  assert(h.calls[0].args.includes("original-submission"));
});

Deno.test("public method schemas accept Swamp's merged global arguments without passing them to the operation", () => {
  equal(
    RunArgsSchema.parse({
      prompt: "Fix it",
      session: "dev",
      kind: "claude",
      cwd: "/work/issue",
    }),
    { prompt: "Fix it" },
  );
  equal(
    EmptySchema.parse({ session: "dev", kind: "claude", cwd: "/work/issue" }),
    {},
  );
});

Deno.test("agent run saves launch and submission intents before sending and pins the selected conversation", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "  Fix the issue.\n" }, h.context, h.dependencies);
  equal(h.calls[0].state?.phase, "launching");
  assert(h.calls[0].args.includes("--cwd"));
  assert(!h.calls[0].args.includes("--branch"));
  assert(!h.calls[0].args.includes("--permission-mode"));
  const prompt = h.calls[2];
  equal(prompt.state?.phase, "submitting");
  equal(prompt.state?.submissionId, "submission-1");
  equal(
    prompt.args[prompt.args.indexOf("--conversation") + 1],
    "conversation-1",
  );
  equal(prompt.stdin, "  Fix the issue.\n");
  equal(h.records.get("result")?.message, "Implemented the fix.");
  await rejects(
    () => runAgent({ prompt: "  Fix the issue.\n" }, h.context, h.dependencies),
    "use resume",
  );
  await rejects(
    () => runAgent({ prompt: "Different task" }, h.context, h.dependencies),
    "another prompt",
  );
  equal(h.calls.length, 3);
});

Deno.test("agent resume retrieves a lost submission instead of sending it again", async () => {
  const h = harness([
    spawned,
    ready(),
    new Error("connection lost"),
    completed(),
  ]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "connection lost",
  );
  equal(h.records.get("state")?.submissionId, "submission-1");
  await resumeAgent(h.context, h.dependencies);
  const last = h.calls[3].args;
  assert(last.includes("wait") && last.includes("--submission"));
  equal(last[last.indexOf("--submission") + 1], "submission-1");
  equal(last[last.indexOf("--conversation") + 1], "conversation-1");
  equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
});

Deno.test("a failed result write keeps the original submission resumable", async () => {
  const h = harness([spawned, ready(), completed(), completed()]);
  const writeResource = h.context.writeResource;
  let failResult = true;
  h.context.writeResource = (spec, name, value) => {
    if (name === "result" && failResult) {
      failResult = false;
      return Promise.reject(new Error("Injected result write failure"));
    }
    return writeResource(spec, name, value);
  };
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "Injected result write failure",
  );
  assert(!h.records.has("result"));
  assert(h.records.get("state")?.phase !== "completed");
  equal(h.records.get("state")?.submissionId, "submission-1");
  const resumed = await resumeAgent(h.context, h.dependencies);
  equal(resumed.dataHandles, [{ name: "result" }, { name: "state" }]);
  equal(h.records.get("state")?.phase, "completed");
  equal(h.records.get("state")?.lastError, undefined);
  equal(h.records.get("result")?.message, "Implemented the fix.");
  const last = h.calls[3].args;
  assert(last.includes("wait"));
  equal(last[last.indexOf("--submission") + 1], "submission-1");
  equal(last[last.indexOf("--conversation") + 1], "conversation-1");
  equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls.length, 4);
});

Deno.test("uncertain spawn never respawns automatically", async () => {
  const h = harness([new Error("lost spawn response"), {
    outcome: "status_unavailable",
    launch: receipt("server-test.submission-1", {
      outcome: "unknown",
      process: "unknown",
      disposition: "unknown",
    }),
  }]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "lost spawn response",
  );
  await rejects(
    () => resumeAgent(h.context, h.dependencies),
    "Launch unknown",
  );
  equal(h.calls.filter((call) => call.args[3] === "spawn").length, 1);
  equal(h.records.get("state")?.phase, "launching");
});

Deno.test("unsupported effort rejection is classified with its response and never relaunched", async () => {
  const rejected = {
    outcome: "rejected",
    message: "Unsupported effort: ultra",
    spawned: null,
    agents: [],
    submission_id: null,
    background_tasks: [],
  };
  for (const code of [0, 1]) {
    const h = harness([{
      code,
      stdout: JSON.stringify(rejected),
      stderr: "",
    }], { effort: "ultra" });
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "discard-agent",
    );
    const state = AgentStateSchema.parse(h.records.get("state"));
    equal(state.phase, "launch_rejected");
    equal(state.outcome, "rejected");
    equal(state.message, rejected.message);
    equal(state.config.effort, "ultra");
    equal(JSON.parse(state.rawResponse!).message, rejected.message);
    equal(state.paneId, undefined);
    equal(state.submissionId, undefined);
    assert(h.writes.some(({ value }) => value.phase === "launch_rejected"));
    assert(!h.records.has("result"));
    await rejects(
      () => resumeAgent(h.context, h.dependencies),
      "discard-agent",
    );
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "already exists",
    );
    equal(h.calls.length, 1);
  }
});

Deno.test("spawn rejection with resources and malformed or uncertain responses stay unresolved", async () => {
  const replies: Reply[] = [
    ...[
      { spawned: spawned.spawned },
      { agents: [agent()] },
      { submission_id: "submission-1" },
      { submission_id: "" },
      { background_tasks: ["worker-1"] },
      { acknowledged: true },
      { turn_id: "turn-1" },
      { project: { name: "created", root: "/work/created" } },
      { restarted: { pane_id: "terminal_7" } },
      { launch_resources: { tab_id: 3 } },
      { agents: null },
      { spawned: { pane_id: "invalid" } },
      { background_tasks: "malformed" },
    ].map((fields) => ({ outcome: "rejected", ...fields })),
    { outcome: "failed" },
    { outcome: "timed_out" },
    { outcome: "interrupted" },
    { code: 1, stdout: "not JSON", stderr: "connection failed" },
    new Error("lost spawn response"),
  ];
  for (const reply of replies) {
    const h = harness([reply, {
      outcome: "status_unavailable",
      launch: receipt("server-test.submission-1", {
        outcome: "unknown",
        process: "unknown",
        disposition: "unknown",
      }),
    }]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    equal(h.records.get("state")?.phase, "launching");
    assert(!h.records.has("result"));
    await rejects(
      () => resumeAgent(h.context, h.dependencies),
      "Launch unknown",
    );
    equal(h.calls.filter((call) => call.args[3] === "spawn").length, 1);
  }
});

Deno.test("failed, timed out, input-needed and expired submissions preserve state without publishing success", async () => {
  for (
    const outcome of [
      "failed",
      "timed_out",
      "needs_input",
      "interrupted",
      "target_changed",
      "target_closed",
      "rejected",
    ]
  ) {
    const failure = completed({ outcome, message: "Inspect the pane" });
    const h = harness([spawned, ready(), {
      code: 1,
      stdout: JSON.stringify(failure),
      stderr: "",
    }, failure]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      outcome,
    );
    assert(!h.records.has("result"));
    equal(h.records.get("state")?.outcome, outcome);
    await rejects(() => resumeAgent(h.context, h.dependencies), outcome);
    equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
  }
});

Deno.test("provider completion requires matching submission and unchanged conversation", async () => {
  for (
    const [value, error] of [
      [completed({ submission_id: "someone-else" }), "saved submission"],
      [completed({ agents: [agent("replacement")] }), "conversation changed"],
    ] as const
  ) {
    const h = harness([spawned, ready(), value]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      error,
    );
    assert(!h.records.has("result"));
  }
});

Deno.test("missing final text completes the provider turn without reusing stale text or retrieving again", async () => {
  for (const message of [null, undefined, "", " \n\t"]) {
    for (const recover of [false, true]) {
      const h = harness([
        spawned,
        { ...ready(), message: "Old status text" },
        ...(recover ? [new Error("Lost response")] : []),
        completed({ message }),
      ]);
      if (recover) {
        await rejects(
          () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
          "Lost response",
        );
      }
      if (recover) await resumeAgent(h.context, h.dependencies);
      else await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
      const state = AgentStateSchema.parse(h.records.get("state"));
      equal(state.phase, "completed");
      equal(state.outcome, "completed");
      equal(state.message, undefined);
      equal(state.backgroundTasks, []);
      equal(h.records.get("result")?.message, undefined);
      const count = h.calls.length;
      await resumeAgent(h.context, h.dependencies);
      equal(h.calls.length, count);
    }
  }
});

Deno.test("missing final text does not mark mismatched or active submissions terminal", async () => {
  for (
    const patch of [
      { submission_id: "other" },
      { agents: [agent("other")] },
      { agents: [{ ...agent(), pane_id: "terminal_8" }] },
      { agents: [agent("conversation-1", "muse")] },
      { background_tasks: ["worker"] },
      { agents: [{ ...agent(), background_tasks: ["worker"] }] },
    ]
  ) {
    const h = harness([
      spawned,
      ready(),
      completed({ message: null, ...patch }),
      new Error("Background still active"),
    ]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    assert(h.records.get("state")?.phase !== "completed_unusable");
    assert(!h.records.has("result"));
  }
});

Deno.test("background interim completion waits for the original conversation's final idle answer", async () => {
  for (
    const patch of [
      { background_tasks: ["worker-1"] },
      { background: true },
      { agents: [{ ...agent(), background: true }] },
    ]
  ) {
    const h = harness([
      spawned,
      ready(),
      completed({ ...patch, message: "Working" }),
      { ...ready(), message: "Final answer" },
    ]);
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    equal(h.calls[3].state?.phase, "background");
    assert(h.calls[3].args.includes("--until"));
    assert(!h.calls[3].args.includes("--submission"));
    equal(h.records.get("result")?.message, "Final answer");
  }
});

Deno.test("empty background completion completes the provider turn without reusing interim text", async () => {
  for (const message of [null, undefined, "", " \n\t"]) {
    for (const recover of [false, true]) {
      const h = harness([
        spawned,
        ready(),
        completed({ background_tasks: ["worker"], message: "Working" }),
        ...(recover ? [new Error("Lost observation")] : []),
        { ...ready(), message },
      ]);
      if (recover) {
        await rejects(
          () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
          "Lost observation",
        );
        equal(h.records.get("state")?.phase, "background");
      }
      if (recover) await resumeAgent(h.context, h.dependencies);
      else await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
      const state = AgentStateSchema.parse(h.records.get("state"));
      equal(state.phase, "completed");
      equal(state.outcome, "completed");
      equal(state.message, undefined);
      equal(state.backgroundTasks, []);
      equal(h.records.get("result")?.message, undefined);
      const count = h.calls.length;
      await resumeAgent(h.context, h.dependencies);
      equal(h.calls.length, count);
    }
  }
});

Deno.test("empty background observations require matching identity, idle state and no workers", async () => {
  for (
    const patch of [
      { agents: [agent("replacement")] },
      { agents: [{ ...agent(), pane_id: "terminal_8" }] },
      { agents: [{ ...agent(), session: "other" }] },
      { agents: [agent("conversation-1", "muse")] },
      {
        agents: [{ ...agent(), agent: { ...agent().agent, state: "working" } }],
      },
      { agents: [{ ...agent(), background_tasks: ["worker"] }] },
      { background_tasks: ["worker"] },
    ]
  ) {
    const h = harness([
      spawned,
      ready(),
      completed({ background_tasks: ["worker"] }),
      { ...ready(), message: null, ...patch },
    ]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    equal(h.records.get("state")?.phase, "background");
    assert(!h.records.has("result"));
  }
});

Deno.test("background timeout does not turn an interim answer into success", async () => {
  const h = harness([
    spawned,
    ready(),
    completed({ background_tasks: ["worker-1"] }),
    {
      outcome: "timed_out",
      agents: ready().agents,
      background_tasks: ["worker-1"],
    },
  ]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "timed_out",
  );
  assert(!h.records.has("result"));
  equal(h.records.get("state")?.phase, "background");
});

Deno.test("readiness and spawn directory are checked before any prompt", async () => {
  const h = harness([spawned, {
    outcome: "ok",
    agents: [{ ...agent(), ready: false, status_available: false }],
  }]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "readiness",
  );
  equal(h.calls.length, 2);
  const wrong = harness([{
    ...spawned,
    spawned: { ...spawned.spawned, cwd: "/work/another" },
  }]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, wrong.context, wrong.dependencies),
    "directory differs",
  );
  equal(wrong.calls.length, 1);
});

Deno.test("an idle draft does not block an explicitly requested guarded prompt", async () => {
  const h = harness([spawned, {
    outcome: "ok",
    agents: [{
      ...agent(),
      ready: false,
      not_ready_reason: "unconsumed_input",
    }],
  }, completed()]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  equal(h.records.get("result")?.outcome, "completed");
});

Deno.test("empty optional workflow settings do not override provider defaults or permissions", async () => {
  const h = harness([spawned, ready(), completed()], {
    model: "",
    effort: " ",
    permissionMode: "",
  });
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const launch = h.calls[0].args;
  assert(!launch.includes("--model"));
  assert(!launch.includes("--effort"));
  assert(!launch.includes("--permission-mode"));
});

Deno.test("Muse and AGY first submissions bind their conversations, while other providers require one", async () => {
  for (const kind of ["muse", "agy"]) {
    const h = harness([
      kind === "agy" ? agyHooks : hooks,
      spawned,
      ready("", kind),
      completed({ agents: [agent(`${kind}-1`, kind)] }),
    ], { kind });
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    assert(!h.calls[3].args.includes("--conversation"));
    equal(h.records.get("result")?.conversationId, `${kind}-1`);
  }
  const missing = harness([spawned, ready("")]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, missing.context, missing.dependencies),
    "conversation to guard",
  );
  equal(missing.calls.length, 2);
});

Deno.test("an acknowledged AGY permission wait pins the first conversation for resume", async () => {
  const reply = completed({
    acknowledged: true,
    turn_id: "1",
    agents: [agent("agy-1", "agy")],
  });
  const h = harness([
    agyHooks,
    spawned,
    ready("", "agy"),
    { ...reply, outcome: "needs_input" },
    reply,
  ], { kind: "agy" });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "needs_input",
  );
  equal(h.records.get("state")?.conversationId, "agy-1");
  equal(h.records.get("state")?.turnId, "1");
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls[4].args.slice(-3), ["--conversation", "agy-1", "--json"]);
  equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
});

Deno.test("first acknowledged Muse and AGY observations guard recovery by conversation and turn", async () => {
  for (const kind of ["muse", "agy"]) {
    const agents = [agent(`${kind}-1`, kind)];
    for (const outcome of ["interrupted", "status_unavailable"]) {
      const h = harness([
        kind === "agy" ? agyHooks : hooks,
        spawned,
        ready("", kind),
        inputInterrupted({ agents, outcome }),
        completed({ agents, turn_id: "other" }),
      ], { kind });
      const run = () =>
        runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
      if (outcome === "status_unavailable") {
        await rejects(run, outcome);
        await rejects(
          () => resumeAgent(h.context, h.dependencies),
          "saved turn ID",
        );
      } else {
        await rejects(run, "saved turn ID");
      }
      equal(h.calls[4].state?.turnId, "turn-1");
      equal(h.calls[4].args.slice(-3), [
        "--conversation",
        `${kind}-1`,
        "--json",
      ]);
      assert(!h.records.has("result"));
    }
    for (
      const patch of [
        { outcome: "target_changed" },
        { outcome: "status_unavailable", submission_id: "other" },
        { outcome: "status_unavailable", agents: [agent("other", "claude")] },
      ]
    ) {
      const h = harness([
        kind === "agy" ? agyHooks : hooks,
        spawned,
        ready("", kind),
        inputInterrupted({ agents, ...patch }),
      ], { kind });
      await rejects(
        () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
        "",
      );
      assert(!h.records.get("state")?.conversationId);
      assert(!h.records.get("state")?.turnId);
    }
  }
});

Deno.test("AGY requires a verified status command even with complete hook wiring", async () => {
  const h = harness([hooks], { kind: "agy" });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "--agy-status",
  );
  equal(h.records.get("state")?.outcome, "hooks_unavailable");
  equal(h.calls.length, 1);
  const broken = harness(
    [agyHooks, spawned, { outcome: "status_unavailable" }],
    { kind: "agy" },
  );
  await rejects(
    () => runAgent({ prompt: "Fix it" }, broken.context, broken.dependencies),
    "--agy-status",
  );
  assert(!broken.calls.some((c) => c.args.includes("prompt")));
});

Deno.test("AGY withholds Git work on sandbox errors, incomplete checks or the wrong checkout", async () => {
  const head = "a".repeat(40);
  for (
    const message of [
      "fatal: not a git repository: /repo/.git/worktrees/issue",
      "PermissionError: [Errno 13] Permission denied",
      `${head}\nissue`,
      `${head}\nmain\ngit-ok`,
      `${"b".repeat(40)}\nissue\ngit-ok`,
    ]
  ) {
    const h = harness([
      agyHooks,
      spawned,
      ready("", "agy"),
      completed({ agents: [agent("agy-1", "agy")], message }),
    ], {
      kind: "agy",
      gitPreflight: { head, branch: "issue", writable: true },
    });
    await rejects(
      () => runAgent({ prompt: "Implement it" }, h.context, h.dependencies),
      "read/write sandbox access",
    );
    equal(h.records.get("state")?.outcome, "git_unavailable");
    assert(String(h.records.get("state")?.lastError).includes(message));
    assert(h.calls[3].stdin?.includes("git rev-parse --verify HEAD"));
    assert(h.calls[3].stdin?.includes("TemporaryFile"));
    assert(!h.calls.some((c) => c.stdin?.includes("Implement it")));
    assert(!h.records.has("result"));
  }
});

Deno.test("AGY can retry a blocked Git check against a linked worktree without changing HEAD", async () => {
  await withArtifacts(async (root) => {
    const git = async (...args: string[]) => {
      const result = await new Deno.Command("git", { args, cwd: root })
        .output();
      assert(result.success, new TextDecoder().decode(result.stderr));
      return new TextDecoder().decode(result.stdout).trim();
    };
    await git("init", "--initial-branch=main");
    await git(
      "-c",
      "user.name=Test",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "--allow-empty",
      "-m",
      "base",
    );
    const head = await git("rev-parse", "HEAD");
    await git("worktree", "add", "-b", "issue", "linked tree");
    const agents = [agent("agy-1", "agy")];
    const h = harness([
      agyHooks,
      spawned,
      ready("", "agy"),
      completed({ agents, message: "Permission denied" }),
    ], {
      kind: "agy",
      gitPreflight: { head, branch: "issue", writable: true },
    });
    await rejects(
      () => runAgent({ prompt: "Implement it" }, h.context, h.dependencies),
      "Assignment withheld",
    );
    const command = h.calls[3].stdin!.split("\n").slice(1).join("\n");
    const probe = await new Deno.Command("/bin/sh", {
      cwd: `${root}/linked tree`,
      args: ["-c", command],
    }).output();
    assert(probe.success, new TextDecoder().decode(probe.stderr));
    equal(await git("-C", "linked tree", "rev-parse", "HEAD"), head);
    equal(await git("-C", "linked tree", "status", "--porcelain"), "");
    let id = 1;
    h.dependencies.id = () => `submission-${++id}`;
    h.replies.push(
      ready("agy-1", "agy"),
      completed({
        agents,
        submission_id: "submission-2",
        message: new TextDecoder().decode(probe.stdout),
      }),
      ready("agy-1", "agy"),
      completed({ agents, submission_id: "submission-3" }),
    );
    await resumeAgent(h.context, h.dependencies);
    equal(h.calls[5].stdin, h.calls[3].stdin);
    equal(h.calls[7].stdin, "Implement it");
    equal(h.records.get("result")?.submissionId, "submission-3");
  });
});

Deno.test("AGY resumes the Git probe before dispatching a separate assignment in the same pane", async () => {
  const head = "a".repeat(40);
  const agents = [agent("agy-1", "agy")];
  const h = harness([
    agyHooks,
    spawned,
    ready("", "agy"),
    completed({
      agents,
      outcome: "needs_input",
      acknowledged: true,
      turn_id: "probe",
    }),
    completed({ agents, turn_id: "probe", message: `${head}\nissue\ngit-ok` }),
    ready("agy-1", "agy"),
    completed({ agents, submission_id: "assignment", turn_id: "review" }),
  ], { kind: "agy", gitPreflight: { head, branch: "issue", writable: false } });
  await rejects(
    () => runAgent({ prompt: "Review it" }, h.context, h.dependencies),
    "needs_input",
  );
  h.dependencies.id = () => "assignment";
  await resumeAgent(h.context, h.dependencies);
  const prompts = h.calls.filter((c) => c.args.includes("prompt"));
  equal(prompts.length, 2);
  assert(!prompts[0].stdin?.includes("TemporaryFile"));
  assert(!prompts[0].stdin?.includes(head));
  equal(prompts[1].stdin, "Review it");
  equal(prompts[1].args.slice(-3), ["--conversation", "agy-1", "--json"]);
  equal(h.records.get("state")?.gitProbe, {
    submissionId: "submission-1",
    passed: true,
  });
  equal(h.records.get("result")?.submissionId, "assignment");
  equal(h.records.get("result")?.turnId, "review");
});

Deno.test("AGY preflight checks project hooks while user-only providers omit the project", async () => {
  for (const kind of ["agy", "codex", "muse"]) {
    const h = harness([
      {
        ...hooks,
        stdout:
          `${kind}:\nscript: /hooks/script (current)\nproject: /work/issue/.agents/hooks.json - 12 of 12 events wired\n` +
          (kind === "agy" ? agyStatus : ""),
      },
      spawned,
      ready("conversation-1", kind),
      completed({ agents: [agent("conversation-1", kind)] }),
    ], { kind });
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    equal(h.calls[0].args, [
      "--session",
      "dev",
      "hooks",
      "status",
      "--agent",
      kind,
      ...(kind === "agy" ? ["--project-dir", "/work/issue"] : []),
    ]);
    assert(h.records.has("result"));
  }
  for (const status of ["missing", "older than this yinz"]) {
    const h = harness([{
      ...hooks,
      stdout: hooks.stdout.replace("(current)", `(${status})`),
    }], { kind: "agy" });
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "hooks",
    );
    equal(h.calls.length, 1);
  }
});

Deno.test("missing or stale hooks fail before launch and are never installed automatically", async () => {
  assert(hooksReady(hooks.stdout));
  assert(
    !hooksReady(hooks.stdout.replace("(current)", "(older than this yinz)")),
  );
  assert(!hooksReady(hooks.stdout.replace("12 of 12", "11 of 12")));
  const h = harness([{
    ...hooks,
    stdout: hooks.stdout.replace("(current)", "(missing)"),
  }], { kind: "codex" });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "hooks",
  );
  equal(h.calls.length, 1);
  assert(!h.calls[0].args.includes("install"));
});

Deno.test("status observation cannot replace the completed task's answer", async () => {
  const h = harness([spawned, ready(), completed(), {
    ...ready(),
    message: "Pane is idle",
  }]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  await statusAgent(h.context, h.dependencies);
  await resumeAgent(h.context, h.dependencies);
  equal(h.records.get("result")?.message, "Implemented the fix.");
  equal(AgentStateSchema.parse(h.records.get("state")).phase, "completed");
  assert(h.records.has("observation"));
});

Deno.test("a failed concurrent status cannot overwrite task state advanced by another invocation", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const original = AgentStateSchema.parse(h.records.get("state"));
  const advanced = {
    ...original,
    phase: "waiting",
    message: "Concurrent progress",
  };
  const dependencies = {
    ...h.dependencies,
    run: () => {
      h.records.set("state", advanced);
      return Promise.resolve({
        code: 1,
        stdout: JSON.stringify({ outcome: "target_changed" }),
        stderr: "",
      });
    },
  };
  await rejects(() => statusAgent(h.context, dependencies), "target_changed");
  equal(h.records.get("state"), advanced);
  equal(h.records.get("observation")?.outcome, "target_changed");
});

Deno.test("completed resume checks every stored identity field", async () => {
  for (
    const field of [
      "session",
      "kind",
      "cwd",
      "paneId",
      "conversationId",
      "submissionId",
      "promptDigest",
    ]
  ) {
    const h = harness([spawned, ready(), completed()]);
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    h.records.set("result", {
      ...h.records.get("result"),
      [field]: field === "paneId" ? "terminal_8" : "different",
    });
    await rejects(
      () => resumeAgent(h.context, h.dependencies),
      "Stored completion",
    );
    equal(h.calls.length, 3);
  }
});

Deno.test("cancellation reaches every CLI call and keeps the submission available for observation", async () => {
  const h = harness([
    spawned,
    ready(),
    new Error("observation cancelled"),
    completed(),
  ]);
  const controller = new AbortController();
  h.context.signal = controller.signal;
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "observation cancelled",
  );
  assert(h.calls.every((call) => call.signal === controller.signal));
  equal(h.records.get("state")?.submissionId, "submission-1");
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls.filter((call) => call.args.includes("prompt")).length, 1);
});

Deno.test("recovery initializes an unstarted task once and validates existing intent", async () => {
  const h = harness([spawned, ready(), completed()]);
  await recoverAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  // Swamp serializes actions on this child; a second caller sees the first write.
  await recoverAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  equal(h.calls.length, 3);
  await rejects(
    () => recoverAgent({ prompt: "Other" }, h.context, h.dependencies),
    "prompt does not match",
  );
  h.context.globalArgs.session = "other";
  await rejects(
    () => recoverAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "configuration changed",
  );
});

Deno.test("terminal failure requires correlated failure and a fresh stopped observation", async () => {
  const failure = completed({ outcome: "failed", acknowledged: true });
  const h = harness([spawned, ready(), failure, failure, ready()]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "has not completed",
  );
  assert(isTerminalFailure(AgentStateSchema.parse(h.records.get("state"))));
  await confirmFailureAgent(h.context, h.dependencies);
  equal(h.records.get("state")?.outcome, "failed");
  equal(h.records.get("observation")?.outcome, "ok");
  assert(!h.records.has("result"));
  equal(
    h.calls[3].args[h.calls[3].args.indexOf("--submission") + 1],
    "submission-1",
  );
});

Deno.test("failure discard rejects uncertain evidence, replacements and background work", async () => {
  const failure = completed({ outcome: "failed", acknowledged: true });
  const cases: [Reply, Reply | undefined, string][] = [
    [completed({ outcome: "timed_out" }), undefined, "No confirmed terminal"],
    [
      completed({ outcome: "failed", submission_id: "other" }),
      undefined,
      "No confirmed terminal",
    ],
    [
      completed({ outcome: "failed", agents: [agent("replacement")] }),
      undefined,
      "No confirmed terminal",
    ],
    [new Error("connection lost"), undefined, "connection lost"],
    [failure, { ...ready(), background_tasks: ["job"] }, "uncertain or active"],
    [failure, {
      outcome: "ok",
      agents: [{ ...agent(), background_tasks: ["job"] }],
    }, "uncertain or active"],
    [failure, {
      outcome: "ok",
      agents: [{ ...agent(), agent: { ...agent().agent, state: "busy" } }],
    }, "uncertain or active"],
    [failure, ready("replacement"), "conversation changed"],
    [failure, { code: 1, stdout: "broken", stderr: "" }, "no valid response"],
  ];
  for (const [recheck, observation, error] of cases) {
    const h = harness([
      spawned,
      ready(),
      failure,
      recheck,
      ...(observation ? [observation] : []),
    ]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "has not completed",
    );
    await rejects(() => confirmFailureAgent(h.context, h.dependencies), error);
    assert(!h.records.has("result"));
  }
});

function unsent(overrides: Record<string, unknown> = {}) {
  return completed({
    outcome: "target_changed",
    prompt_delivery: "not_sent",
    acknowledged: false,
    turn_id: null,
    message: "Preparation failed; inspect the composer before reuse.",
    ...overrides,
  });
}

Deno.test("unsent failure confirmation retrieves the original and preserves it separately from fresh status", async () => {
  for (
    const outcome of [
      "target_changed",
      "target_closed",
      "status_unavailable",
      "interrupted",
      "timed_out",
      "failed",
    ]
  ) {
    const failure = unsent({ outcome });
    const h = harness([spawned, ready(), failure, failure, {
      outcome: "ok",
      agents: [{
        ...agent(),
        ready: false,
        not_ready_reason: "unconsumed_input",
      }],
    }]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "has not completed",
    );
    assert(isTerminalFailure(AgentStateSchema.parse(h.records.get("state"))));
    await confirmFailureAgent(h.context, h.dependencies);
    equal(JSON.parse(String(h.records.get("state")?.rawResponse)), failure);
    equal(h.records.get("observation")?.outcome, "ok");
    equal(h.calls.map((call) => call.args[3]), [
      "spawn",
      "wait",
      "prompt",
      "wait",
      "status",
    ]);
    assert(h.calls[3].args.includes("submission-1"));
    assert(h.calls[3].args.includes("conversation-1"));
    assert(!h.records.has("result"));
  }
});

Deno.test("unsent confirmation rejects legacy, malformed, uncorrelated and uncertain delivery evidence", async () => {
  const cases = [
    { prompt_delivery: undefined },
    { prompt_delivery: undefined, outcome: "failed" },
    { prompt_delivery: "started" },
    { prompt_delivery: "started", outcome: "failed" },
    { prompt_delivery: null },
    { prompt_delivery: "never_sent" },
    { outcome: "ok" },
    { outcome: "submitted" },
    { outcome: "completed" },
    { outcome: "needs_input" },
    { outcome: "rejected" },
    { submission_id: undefined },
    { submission_id: "unknown" },
    { agents: [] },
    { agents: [agent(), agent()] },
    { agents: [{ ...agent(), pane_id: "terminal_8" }] },
    { agents: [{ ...agent(), session: "other" }] },
    { agents: [agent("other")] },
    { agents: [agent("conversation-1", "codex")] },
    { acknowledged: true },
    { turn_id: "turn-1" },
    { turn_id: "" },
    { background_tasks: ["work"] },
    { agents: [{ ...agent(), background_tasks: ["work"] }] },
  ];
  for (const patch of cases) {
    const failure = unsent(patch);
    const h = harness([spawned, ready(), unsent(), failure]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "has not completed",
    );
    await rejects(
      () => confirmFailureAgent(h.context, h.dependencies),
      patch.prompt_delivery === null || patch.prompt_delivery === "never_sent"
        ? "no valid agent response"
        : "No confirmed terminal",
    );
    assert(!isTerminalFailure(AgentStateSchema.parse(h.records.get("state"))));
    assert(!h.records.has("observation"));
    assert(!h.records.has("result"));
  }
});

Deno.test("unsent discard requires fresh idle identity and drained writers but permits a leftover marker", async () => {
  const statuses = [
    { ...agent(), ready: false, not_ready_reason: "clearing_draft" },
    { ...agent(), ready: true, not_ready_reason: "pending_submission" },
    { ...agent(), ready: false, not_ready_reason: "unresolved_turn" },
    { ...agent(), ready: false },
    { ...agent(), status_available: false },
    { ...agent(), prompt_supported: false },
    { ...agent(), agent: { ...agent().agent, state: "busy" } },
    { ...agent(), agent: { ...agent().agent, state: "waiting" } },
    { ...agent(), background_tasks: ["work"] },
    { ...agent(), session: "other" },
    { ...agent(), pane_id: "terminal_8" },
    agent("other"),
    agent("conversation-1", "codex"),
  ];
  for (const status of statuses) {
    const h = harness([spawned, ready(), unsent(), unsent(), {
      outcome: "ok",
      agents: [status],
    }]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "has not completed",
    );
    await rejects(() => confirmFailureAgent(h.context, h.dependencies), "");
    equal(JSON.parse(String(h.records.get("state")?.rawResponse)), unsent());
    assert(!h.records.has("result"));
  }
});

Deno.test("control placement resolves tab zero and current tab before each launch, with no lookup on resume", async () => {
  for (const tab of [0, 9]) {
    const h = harness([
      [{ id: 1, is_plugin: true, tab_id: 77 }, {
        id: 1,
        is_plugin: false,
        tab_id: tab,
      }],
      spawned,
      ready(),
      completed(),
    ], { control: { session: "dev", paneId: "terminal_1" } });
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    equal(h.calls[0].args, [
      "--session",
      "dev",
      "action",
      "list-panes",
      "--json",
    ]);
    const spawn = h.calls[1].args;
    equal(spawn[spawn.indexOf("--tab") + 1], String(tab));
    const count = h.calls.length;
    await resumeAgent(h.context, h.dependencies);
    equal(h.calls.length, count);
  }
});

Deno.test("unresolved control panes reject launches without falling back to automatic placement", async () => {
  for (
    const reply of [
      [],
      [{ id: 1, is_plugin: true, tab_id: 0 }],
      [{ id: 2, is_plugin: false, tab_id: 0 }],
      { code: 1, stdout: "", stderr: "session missing" },
      { code: 0, stdout: "invalid JSON", stderr: "" },
      [{ id: 1, is_plugin: false, tab_id: null }],
    ]
  ) {
    const h = harness([reply], {
      control: { session: "dev", paneId: "terminal_1" },
    });
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    assert(h.calls.every((call) => !call.args.includes("spawn")));
    equal(h.records.get("state")?.phase, "preflight");
  }
  const mismatch = harness([], {
    control: { session: "other", paneId: "terminal_1" },
  });
  await rejects(
    () =>
      runAgent({ prompt: "Fix it" }, mismatch.context, mismatch.dependencies),
    "different session",
  );
  equal(mismatch.calls.length, 0);
});

Deno.test("a controlled worker resumes its original submission without resolving or spawning again", async () => {
  const h = harness([
    [{ id: 1, is_plugin: false, tab_id: 0 }],
    spawned,
    ready(),
    new Error("connection lost"),
    completed(),
  ], { control: { session: "dev", paneId: "terminal_1" } });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "connection lost",
  );
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls.map((call) => call.args[3]), [
    "list-panes",
    "spawn",
    "wait",
    "prompt",
    "wait",
  ]);
  const wait = h.calls[4].args;
  equal(wait[wait.indexOf("--submission") + 1], "submission-1");
});

Deno.test("worker placement sends the full controller reference for server resolution", async () => {
  for (const stackWorkers of [false, true]) {
    const h = harness([spawned, ready(), completed()], {
      control: {
        session: "dev",
        paneId: "terminal_1",
        paneRef: "123456abcdef",
      },
      stackWorkers,
    });
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    const args = h.calls[0].args;
    const flag = stackWorkers ? "--stack-for-ref" : "--tab-for-ref";
    equal(args[args.indexOf(flag) + 1], "123456abcdef");
    assert(!args.includes("terminal_1"));
  }
});

Deno.test("controller stack launch uses the owner rather than a tab snapshot", async () => {
  const h = harness([
    [{ id: 1, is_plugin: false, tab_id: 0 }],
    spawned,
    ready(),
    completed(),
  ], { control: { session: "dev", paneId: "terminal_1" }, stackWorkers: true });
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const args = h.calls.find((c) => c.args.includes("spawn"))!.args;
  equal(args[args.indexOf("--stack-for") + 1], "terminal_1");
  assert(!args.includes("--tab"));
});

Deno.test("pane metadata is sent as sorted launch arguments", async () => {
  const h = harness([spawned, ready(), completed()], {
    paneMetadata: {
      "z.last": [1, null],
      "yinz.lifecycle.worker": { taskId: "t", role: "implement" },
    },
  });
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const args = h.calls.find((c) => c.args.includes("spawn"))!.args;
  const metadata = args.flatMap((arg, index) =>
    args[index - 1] === "--metadata" ? [arg] : []
  );
  equal(metadata, [
    'yinz.lifecycle.worker={"taskId":"t","role":"implement"}',
    "z.last=[1,null]",
  ]);
  assert(args.indexOf("--metadata") < args.indexOf("--launch-id"));
});

Deno.test("pane metadata is never sent to a server without the launch feature", async () => {
  const h = harness([spawned], {
    paneMetadata: { "yinz.lifecycle.worker": { taskId: "t" } },
  });
  const run = h.dependencies.run;
  h.dependencies.run = (args, stdin, signal) =>
    args[3] === "launch-support"
      ? Promise.resolve({
        code: 0,
        stdout: JSON.stringify({ ...launchSupport, launch_features: [] }),
        stderr: "",
      })
      : run(args, stdin, signal);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "pane-metadata launch support is required; launch was not sent",
  );
  assert(h.calls.every((call) => !call.args.includes("spawn")));
  const state = AgentStateSchema.parse(h.records.get("state"));
  equal(state.phase, "preflight");
  equal(state.launchId, undefined);

  // The CLI refuses these before sending, after the launch intent would be saved.
  const accepts = (paneMetadata: Record<string, unknown>) =>
    AgentConfigSchema.safeParse({
      session: "dev",
      kind: "claude",
      cwd: "/work/issue",
      paneMetadata,
    }).success;
  for (const key of ["", "has=equals", "-dash", "nul\0key", "lone\ud800"]) {
    assert(!accepts({ [key]: 1 }), JSON.stringify(key));
  }
  // Yinz's JSON parser rejects the `\udXXX` escape JSON.stringify gives an unpaired surrogate.
  assert(!accepts({ key: "lone\udc00" }));
  assert(!accepts({ key: { nested: ["\ud800"] } }));
  assert(!accepts({ key: { ["lone\ud800"]: 1 } }));
  assert(accepts({ key: "paired 😀" }));
  const nested = (levels: number): unknown =>
    levels === 0 ? 1 : [nested(levels - 1)];
  assert(accepts({ deep: nested(31) }));
  assert(!accepts({ deep: nested(32) }));
  // `{"big":"…"}` is 10 bytes of envelope around the value.
  assert(accepts({ big: "x".repeat(64 * 1024 - 10) }));
  assert(!accepts({ big: "x".repeat(64 * 1024 - 9) }));
});

Deno.test("cleanup preserves evidence and retries guarded close failures", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const result = structuredClone(h.records.get("result"));
  h.replies.push([{ id: 7, is_plugin: false }], { outcome: "target_changed" });
  await rejects(
    () => cleanupAgent(h.context, h.dependencies),
    "cleanup blocked",
  );
  assert(!h.records.get("state")!.cleanedUp);
  equal(h.records.get("result"), result);
  h.replies.push([{ id: 7, is_plugin: false }], { outcome: "ok" });
  await cleanupAgent(h.context, h.dependencies);
  const args = h.calls.at(-1)!.args;
  equal(args[args.indexOf("--submission") + 1], "submission-1");
  equal(args[args.indexOf("--conversation") + 1], "conversation-1");
  const count = h.calls.length;
  await cleanupAgent(h.context, h.dependencies);
  equal(h.calls.length, count);
});

Deno.test("cleanup reconciles an already absent worker without closing another pane", async () => {
  const h = harness([spawned, ready(), completed(), [{
    id: 8,
    is_plugin: false,
  }]]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  await cleanupAgent(h.context, h.dependencies);
  assert(h.records.get("state")!.cleanedUp);
  assert(!h.calls.some((c) => c.args.includes("close-completed")));
});

Deno.test("cleanup rejection reports Yinz's reason and malformed replies honestly", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  h.replies.push([{ id: 7, is_plugin: false }], {
    code: 1,
    stdout: JSON.stringify({
      outcome: "rejected",
      message: "worker background work is still running",
    }),
    stderr: "",
  });
  await rejects(
    () => cleanupAgent(h.context, h.dependencies),
    "Worker cleanup blocked: rejected: worker background work is still running",
  );
  h.replies.push([{ id: 7, is_plugin: false }], {
    code: 1,
    stdout: "",
    stderr: "connection refused",
  });
  await rejects(
    () => cleanupAgent(h.context, h.dependencies),
    "no valid agent response (exit 1): connection refused",
  );
  assert(!h.records.get("state")!.cleanedUp);
});

function inputInterrupted(overrides: Record<string, unknown> = {}) {
  return {
    outcome: "interrupted",
    submission_id: "submission-1",
    acknowledged: true,
    prompt_delivery: "started",
    turn_id: "turn-1",
    message:
      "Observation of the accepted turn was interrupted. The turn may still be running.",
    agents: [{
      ...agent(),
      agent: { ...agent().agent, state: "busy" },
      ready: false,
      not_ready_reason: "not_idle",
    }],
    ...overrides,
  };
}

Deno.test("input-interrupted prompt observation keeps observing the original submission", async () => {
  const h = harness([
    spawned,
    ready(),
    inputInterrupted(),
    completed({
      acknowledged: true,
      prompt_delivery: "started",
      turn_id: "turn-1",
      agents: [{
        ...agent(),
        ready: false,
        not_ready_reason: "unconsumed_input",
      }],
    }),
  ]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  equal(h.records.get("state")?.phase, "completed");
  equal(h.records.get("result")?.turnId, "turn-1");
  equal(h.calls.map((call) => call.args[3]), [
    "spawn",
    "wait",
    "prompt",
    "wait",
  ]);
  const args = h.calls.at(-1)!.args;
  equal(args[args.indexOf("--submission") + 1], "submission-1");
  equal(args[args.indexOf("--conversation") + 1], "conversation-1");
  assert(!args.includes("--until"));
});

Deno.test("a provider-reported interruption still fails after the submission wait", async () => {
  const interrupted = inputInterrupted({
    message: "The turn was interrupted.",
    agents: ready().agents,
  });
  const h = harness([spawned, ready(), inputInterrupted(), interrupted]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "interrupted",
  );
  assert(!h.records.has("result"));
  equal(h.records.get("state")?.outcome, "interrupted");
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 1);
});

Deno.test("an unacknowledged or uncorrelated interruption is not re-observed", async () => {
  for (
    const patch of [
      { acknowledged: false, turn_id: null },
      { submission_id: "another-submission" },
      { prompt_delivery: "not_sent", acknowledged: false, turn_id: null },
    ]
  ) {
    const h = harness([spawned, ready(), inputInterrupted(patch)]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    assert(!h.records.has("result"));
    equal(h.calls.map((call) => call.args[3]), ["spawn", "wait", "prompt"]);
  }
});

Deno.test("stack placement never silently falls back without a controller", async () => {
  const h = harness([], { stackWorkers: true });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "require a control pane",
  );
  equal(h.calls.length, 0);
});

Deno.test("submission continuation retains the original conversation and recovers a lost acknowledgement without another prompt", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent(
    { prompt: "Original investigation" },
    h.context,
    h.dependencies,
  );
  const origin = AgentStateSchema.parse(h.records.get("state"));
  h.dependencies.id = () => "submission-2";
  h.replies.push(ready(), new Error("Lost continuation acknowledgement"));
  const args = {
    id: "a6da10b0-c980-4b82-b920-000000000001",
    prompt: "Submit the existing findings through Swamp",
  };
  await rejects(
    () => continueAgent(args, h.context, h.dependencies),
    "Lost continuation acknowledgement",
  );
  const pending = AgentStateSchema.parse(h.records.get("state"));
  equal(pending.prompt, origin.prompt);
  equal(pending.promptDigest, origin.promptDigest);
  equal(pending.continuation?.previousSubmissionId, origin.submissionId);
  equal(pending.submissionId, "submission-2");
  h.replies.push(completed({ submission_id: "submission-2", message: null }));
  await continueAgent(args, h.context, h.dependencies);
  equal(h.calls.filter((c) => c.args.includes("spawn")).length, 1);
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 2);
  equal(
    h.calls.at(-1)?.args[h.calls.at(-1)!.args.indexOf("--submission") + 1],
    "submission-2",
  );
  equal(h.records.get("result")?.message, undefined);
  await continueAgent(args, h.context, h.dependencies);
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 2);
});

Deno.test("delayed continuation retries cannot repeat provider work or overwrite turn history", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Investigate" }, h.context, h.dependencies);
  const turns = [1, 2, 3].map((index) => ({
    id: `a6da10b0-c980-4b82-b920-00000000000${index}`,
    prompt: `Submit established findings ${index}`,
  }));
  for (const [index, turn] of turns.entries()) {
    const submission = `submission-${index + 2}`;
    h.dependencies.id = () => submission;
    h.replies.push(ready(), completed({ submission_id: submission }));
    await continueAgent(turn, h.context, h.dependencies);
  }
  const records = structuredClone([...h.records]);
  const calls = h.calls.length;
  const writes = h.writes.length;
  for (const turn of turns.slice(0, -1)) {
    await rejects(
      () => continueAgent(turn, h.context, h.dependencies),
      "already used by an older turn",
    );
    await rejects(
      () =>
        continueAgent(
          { ...turn, prompt: "Changed request" },
          h.context,
          h.dependencies,
        ),
      "different prompt",
    );
  }
  equal([...h.records], records);
  equal(h.calls.length, calls);
  equal(h.writes.length, writes);
  await continueAgent(turns[2], h.context, h.dependencies);
  equal(h.calls.length, calls);
});

Deno.test("continuation fails closed on incomplete or cyclic history and existing snapshots", async () => {
  for (const fault of ["missing", "malformed", "cycle", "existing"]) {
    const h = harness([spawned, ready(), completed()]);
    await runAgent({ prompt: "Investigate" }, h.context, h.dependencies);
    const first = {
      id: "a6da10b0-c980-4b82-b920-000000000001",
      prompt: "Submit findings",
    };
    h.dependencies.id = () => "submission-2";
    h.replies.push(ready(), completed({ submission_id: "submission-2" }));
    await continueAgent(first, h.context, h.dependencies);
    const next = { ...first, id: "a6da10b0-c980-4b82-b920-000000000002" };
    const key = `turn-${first.id}`;
    if (fault === "missing") h.records.delete(key);
    if (fault === "malformed") h.records.set(key, { phase: "completed" });
    if (fault === "cycle") {
      h.records.set(key, structuredClone(h.records.get("state")!));
    }
    if (fault === "existing") {
      h.records.set(`turn-${next.id}`, structuredClone(h.records.get(key)!));
    }
    const records = structuredClone([...h.records]);
    const calls = h.calls.length;
    const writes = h.writes.length;
    await rejects(
      () => continueAgent(next, h.context, h.dependencies),
      fault === "malformed"
        ? "invalid_type"
        : fault === "existing"
        ? "snapshot already exists"
        : fault === "cycle"
        ? "history contains a cycle"
        : "history is missing",
    );
    equal([...h.records], records);
    equal(h.calls.length, calls);
    equal(h.writes.length, writes);
  }
});

Deno.test("continuation refuses active, cleaned or replacement conversations without launching another worker", async () => {
  const args = {
    id: "a6da10b0-c980-4b82-b920-000000000001",
    prompt: "Submit existing evidence",
  };
  for (const scenario of ["active", "cleaned", "replacement"] as const) {
    const h = harness([spawned, ready(), completed()]);
    await runAgent({ prompt: "Investigate" }, h.context, h.dependencies);
    const state = AgentStateSchema.parse(h.records.get("state"));
    if (scenario === "active") state.phase = "waiting";
    if (scenario === "cleaned") state.cleanedUp = true;
    h.records.set("state", state);
    if (scenario === "replacement") h.replies.push(ready("replacement"));
    await rejects(
      () => continueAgent(args, h.context, h.dependencies),
      scenario === "replacement"
        ? "conversation changed"
        : "original completed",
    );
    equal(h.calls.filter((c) => c.args.includes("spawn")).length, 1);
    equal(h.calls.filter((c) => c.args.includes("prompt")).length, 1);
  }
});

Deno.test("a different continuation cannot replace a timed-out turn's saved identity or prompt", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Investigate" }, h.context, h.dependencies);
  h.dependencies.id = () => "submission-2";
  const args = {
    id: "a6da10b0-c980-4b82-b920-000000000001",
    prompt: "Submit the original findings",
  };
  h.replies.push(
    ready(),
    completed({
      outcome: "timed_out",
      submission_id: "submission-2",
      acknowledged: true,
    }),
  );
  await rejects(
    () => continueAgent(args, h.context, h.dependencies),
    "timed_out",
  );
  const pending = structuredClone(h.records.get("state"));
  const writes = h.writes.length;
  const calls = h.calls.length;
  await rejects(
    () =>
      continueAgent(
        {
          id: "a6da10b0-c980-4b82-b920-000000000002",
          prompt: "Different request",
        },
        h.context,
        h.dependencies,
      ),
    "original completed, retained conversation",
  );
  equal(h.records.get("state"), pending);
  equal(h.writes.length, writes);
  equal(h.calls.length, calls);
  h.replies.push(completed({ submission_id: "submission-2" }));
  await continueAgent(args, h.context, h.dependencies);
  equal(h.records.get("result")?.submissionId, "submission-2");
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 2);
  equal(h.calls.filter((c) => c.args.includes("spawn")).length, 1);
});

Deno.test("launch transaction resumes the original started operation after a lost reply without spawning twice", async () => {
  const h = harness([
    new Error("lost reply"),
    { ...spawned, launch: receipt("server-test.submission-1") },
    ready(),
    completed(),
  ]);
  await rejects(
    () =>
      runAgent({ prompt: "Original approved task" }, h.context, h.dependencies),
    "lost reply",
  );
  const intent = AgentStateSchema.parse(h.records.get("state"));
  equal(intent.phase, "launching");
  equal(intent.launchId, "server-test.submission-1");
  equal(intent.submissionId, undefined);
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls.map((call) => call.args[3]), [
    "spawn",
    "launch-status",
    "wait",
    "prompt",
  ]);
  equal(h.calls[3].stdin, "Original approved task");
  equal(h.records.get("result")?.promptDigest, intent.promptDigest);
});

Deno.test("launch transaction pending and unknown observations retain exact intent and never submit", async () => {
  const h = harness([
    {
      outcome: "status_unavailable",
      launch: receipt("server-test.submission-1", {
        outcome: "pending",
        phase: "prepares",
        process: "not_started",
        disposition: "reserved",
      }),
    },
    {
      outcome: "status_unavailable",
      launch: receipt("server-test.submission-1", {
        outcome: "unknown",
        process: "unknown",
        disposition: "unknown",
      }),
    },
  ]);
  await rejects(
    () => runAgent({ prompt: "Original task" }, h.context, h.dependencies),
    "Launch pending",
  );
  await rejects(() => resumeAgent(h.context, h.dependencies), "Launch unknown");
  const state = AgentStateSchema.parse(h.records.get("state"));
  equal(state.launchId, "server-test.submission-1");
  equal(state.prompt, "Original task");
  equal(state.submissionId, undefined);
  equal(h.calls.map((call) => call.args[3]), ["spawn", "launch-status"]);
});

Deno.test("launch transaction refuses a changed digest or server on observation", async () => {
  for (
    const changed of [{ request_digest: "b".repeat(64) }, {
      server_instance: "replacement",
    }]
  ) {
    const h = harness([
      {
        outcome: "status_unavailable",
        launch: receipt("server-test.submission-1", {
          outcome: "pending",
          process: "not_started",
          disposition: "reserved",
        }),
      },
      { ...spawned, launch: receipt("server-test.submission-1", changed) },
    ]);
    await rejects(
      () => runAgent({ prompt: "Original task" }, h.context, h.dependencies),
      "Launch pending",
    );
    await rejects(
      () => resumeAgent(h.context, h.dependencies),
      "does not match",
    );
    equal(h.records.get("state")?.launchRequestDigest, "a".repeat(64));
    equal(h.records.get("state")?.submissionId, undefined);
    equal(h.calls.filter((call) => call.args[3] === "spawn").length, 1);
  }
});

function issue85Proof(overrides: Record<string, unknown> = {}) {
  return {
    server_instance: "server-test",
    session: "dev",
    pane_id: "terminal_7",
    kind: "claude",
    cwd: "/work/issue",
    conversation_id: "conversation-1",
    submission_id: "submission-1",
    turn_id: null,
    prompt_id: "provider-prompt",
    acknowledged: true,
    prompt_delivery: "started",
    outcome: "completed",
    message: "Finished before closure.",
    answered: true,
    quiescent: true,
    ...overrides,
  };
}
function issue85Retained(overrides: Record<string, unknown> = {}) {
  return {
    outcome: "completed",
    agents: [],
    submission_id: "submission-1",
    turn_id: null,
    acknowledged: true,
    prompt_delivery: "started",
    server_instance: "server-test",
    retained_submission: issue85Proof(),
    ...overrides,
  };
}
Deno.test("issue85 legacy closed target preserves its actual diagnostic", async () => {
  const h = harness([spawned, ready(), {
    outcome: "status_unavailable",
    submission_id: "submission-1",
    acknowledged: true,
  }, {
    outcome: "target_closed",
    agents: [],
    message: "target pane does not exist",
  }]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "status_unavailable",
  );
  await rejects(
    () => resumeAgent(h.context, h.dependencies),
    "target_closed: target pane does not exist",
  );
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 1);
});
Deno.test("issue85 retained completion is durable before result publication and resumes without live wait", async () => {
  const h = harness([spawned, ready(), {
    outcome: "status_unavailable",
    submission_id: "submission-1",
    acknowledged: true,
  }, issue85Retained()]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "status_unavailable",
  );
  const write = h.context.writeResource;
  let interrupted = false;
  h.context.writeResource = (...args) => {
    if (args[1] === "result" && !interrupted) {
      interrupted = true;
      return Promise.reject(new Error("controller interrupted"));
    }
    return write(...args);
  };
  await rejects(
    () => resumeAgent(h.context, h.dependencies),
    "controller interrupted",
  );
  assert(h.records.get("state")?.retainedSubmission);
  const calls = h.calls.length;
  await resumeAgent(h.context, h.dependencies);
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls.length, calls);
  equal(h.records.get("state")?.phase, "completed");
  equal(h.records.get("result")?.message, "Finished before closure.");
});
Deno.test("issue85 retained completion rejects conflicting or missing positive facts", async () => {
  for (
    const patch of [
      { server_instance: "another-server" },
      { conversation_id: "replacement" },
      { submission_id: "another-submission" },
      { cwd: "/elsewhere" },
      { pane_id: "terminal_9" },
      { answered: false },
      { quiescent: false },
      { outcome: "interrupted" },
      { acknowledged: false },
      { prompt_delivery: "not_sent" },
      { kind: "codex" },
    ]
  ) {
    const h = harness([
      spawned,
      ready(),
      issue85Retained({ retained_submission: issue85Proof(patch) }),
    ]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      "",
    );
    assert(!h.records.has("result"));
  }
});

Deno.test("issue85 positive interruption remains distinct on repeated original-submission recovery", async () => {
  const interrupted = {
    outcome: "interrupted",
    submission_id: "submission-1",
    acknowledged: true,
    prompt_delivery: "started",
    turn_id: "turn-1",
    message: "The turn was interrupted.",
    agents: ready().agents,
  };
  const h = harness([
    spawned,
    ready(),
    {
      outcome: "status_unavailable",
      submission_id: "submission-1",
      acknowledged: true,
    },
    interrupted,
    interrupted,
  ]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "status_unavailable",
  );
  for (let attempt = 0; attempt < 2; attempt++) {
    await rejects(() => resumeAgent(h.context, h.dependencies), "interrupted");
    equal(h.records.get("state")?.outcome, "interrupted");
    assert(!h.records.has("result"));
    assert(!h.records.get("state")?.retainedSubmission);
  }
  equal(h.calls.filter((c) => c.args.includes("prompt")).length, 1);
});

function busyRow(overrides: Record<string, unknown> = {}) {
  return {
    ...agent(),
    agent: { ...agent().agent, state: "busy" },
    ready: false,
    not_ready_reason: "not_idle",
    ...overrides,
  };
}
function stateRow(state: string) {
  return { ...agent(), agent: { ...agent().agent, state }, ready: false };
}

Deno.test("cleanup records structured refusals with the exact thrown text", async () => {
  const h = harness([spawned, ready(), completed()]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const cases: [string, string, unknown[], boolean][] = [
    ["rejected", "worker is Busy, not idle", [busyRow()], true],
    ["rejected", "worker background work is still running", [{
      ...agent(),
      background: true,
    }], true],
    ["rejected", "a Yinz prompt write to the worker is still in flight", [{
      ...agent(),
      ready: false,
      not_ready_reason: "pending_submission",
    }], true],
    ["rejected", "a Yinz control operation on the worker is still in flight", [
      { ...agent(), ready: false, not_ready_reason: "clearing_draft" },
    ], true],
    // A pending non-prompt control reports no not-ready reason; the exact
    // guard text still identifies it as transient.
    [
      "rejected",
      "a Yinz control operation on the worker is still in flight",
      [agent()],
      true,
    ],
    ["rejected", "worker has an unresolved accepted turn", [{
      ...agent(),
      ready: false,
      not_ready_reason: "unresolved_turn",
    }], true],
    ["rejected", "worker is Waiting, not idle", [stateRow("waiting")], false],
    ["rejected", "worker is Exited, not idle", [stateRow("exited")], false],
    ["rejected", "worker is Busy, not idle", [
      busyRow({
        agent: { kind: "claude", session_id: "conversation-2", state: "busy" },
      }),
    ], false],
    [
      "rejected",
      "worker is Busy, not idle",
      [busyRow({ session: "other" })],
      false,
    ],
    ["rejected", "worker is Busy, not idle", [
      busyRow({ pane_id: "terminal_8" }),
    ], false],
    ["rejected", "worker is Busy, not idle", [], false],
    [
      "rejected",
      "submission submission-1 is not the worker's latest submission (submission-2)",
      [busyRow()],
      false,
    ],
    [
      "rejected",
      "submission submission-1 is not retained for this worker",
      [busyRow()],
      false,
    ],
    [
      "rejected",
      "submission submission-1 has no acknowledged completed result in this conversation (outcome unresolved)",
      [busyRow()],
      false,
    ],
    [
      "rejected",
      "close-completed requires the worker's conversation",
      [busyRow()],
      false,
    ],
    ["rejected", "worker cleanup would affect other panes", [busyRow()], false],
    ["rejected", "worker pane could not be closed", [busyRow()], false],
    ["status_unavailable", "worker status is unavailable", [busyRow()], false],
  ];
  for (const [outcome, message, agents, retryable] of cases) {
    h.replies.push([{ id: 7, is_plugin: false }], {
      code: 1,
      stdout: JSON.stringify({ outcome, message, agents }),
      stderr: "",
    });
    const thrown = `Worker cleanup blocked: ${outcome}: ${message}`;
    let error: unknown;
    try {
      await cleanupAgent(h.context, h.dependencies);
    } catch (caught) {
      error = caught;
    }
    assert(error instanceof Error, `${message}: expected a refusal`);
    equal(error.message, thrown);
    const state = AgentStateSchema.parse(h.records.get("state"));
    equal(state.cleanupRefusal, {
      outcome,
      message,
      thrown,
      retryable,
      submissionId: "submission-1",
      conversationId: "conversation-1",
      observedAt: "2026-11-03T12:00:00.000Z",
    });
    assert(!state.cleanedUp);
  }
  h.replies.push({ code: 1, stdout: "", stderr: "server busy" });
  await rejects(
    () => cleanupAgent(h.context, h.dependencies),
    "Cannot inspect worker before cleanup",
  );
  equal(h.records.get("state")?.cleanupRefusal, {
    outcome: "list_panes_failed",
    thrown: "Cannot inspect worker before cleanup",
    retryable: true,
    submissionId: "submission-1",
    conversationId: "conversation-1",
    observedAt: "2026-11-03T12:00:00.000Z",
  });
  h.replies.push([{ id: 7, is_plugin: false }], {
    code: 1,
    stdout: "",
    stderr: "connection refused",
  });
  const invalid =
    "Worker cleanup returned no valid agent response (exit 1): connection refused";
  await rejects(() => cleanupAgent(h.context, h.dependencies), invalid);
  equal(h.records.get("state")?.cleanupRefusal, {
    outcome: "transport_error",
    thrown: invalid,
    retryable: true,
    submissionId: "submission-1",
    conversationId: "conversation-1",
    observedAt: "2026-11-03T12:00:00.000Z",
  });
  // CLI output keeps its trailing whitespace in the saved text, so the
  // controller's exact comparison matches the error it received.
  for (
    const [stdout, stderr] of [["", "Error: connection refused\n"], ["", ""]]
  ) {
    h.replies.push([{ id: 7, is_plugin: false }], { code: 1, stdout, stderr });
    let error: unknown;
    try {
      await cleanupAgent(h.context, h.dependencies);
    } catch (caught) {
      error = caught;
    }
    assert(
      error instanceof Error,
      `${JSON.stringify(stderr)}: expected a refusal`,
    );
    equal(
      error.message,
      `Worker cleanup returned no valid agent response (exit 1): ${stderr}`,
    );
    const refusal =
      AgentStateSchema.parse(h.records.get("state")).cleanupRefusal;
    equal(refusal?.thrown, error.message);
    equal(refusal?.outcome, "transport_error");
    equal(refusal?.retryable, true);
  }
  h.replies.push([{ id: 7, is_plugin: false }], { outcome: "ok" });
  await cleanupAgent(h.context, h.dependencies);
  const cleaned = AgentStateSchema.parse(h.records.get("state"));
  equal(cleaned.cleanupRefusal, undefined);
  equal(cleaned.cleanedUp, true);
});

Deno.test("cleanup of an unfinished worker records a non-retryable refusal", async () => {
  const h = harness([spawned, ready(), {
    outcome: "timed_out",
    submission_id: "submission-1",
    acknowledged: true,
    prompt_delivery: "started",
    agents: [busyRow()],
  }]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "timed_out",
  );
  const count = h.calls.length;
  await rejects(
    () => cleanupAgent(h.context, h.dependencies),
    "Worker is not ready for cleanup",
  );
  equal(h.calls.length, count);
  const refusal = AgentStateSchema.parse(h.records.get("state")).cleanupRefusal;
  equal(refusal?.outcome, "not_ready");
  equal(refusal?.retryable, false);
  equal(refusal?.thrown, "Worker is not ready for cleanup");
});

Deno.test("close-completed refusal classification is pinned to the Rust CloseCompleted wording", async () => {
  const handler = await Deno.readTextFile(
    new URL(
      "../../../yinz-agent-control/src/close_completed.rs",
      import.meta.url,
    ),
  );
  for (const fragment of CLOSE_COMPLETED_CORRELATION_REFUSALS) {
    assert(handler.includes(fragment), `Rust no longer says: ${fragment}`);
  }
  for (const message of CLOSE_COMPLETED_TRANSIENT_REFUSALS) {
    if (message === "worker is Busy, not idle") continue;
    assert(handler.includes(`"${message}"`), `Rust no longer says: ${message}`);
  }
  // `worker is {state}, not idle` renders AgentState's Display (Busy, Waiting,
  // Exited); only Busy is transient.
  assert(handler.includes('"worker is {}, not idle"'));
  assert(handler.includes('"worker status is unavailable"'));
  assert(handler.includes("AgentOutcome::StatusUnavailable"));
});

Deno.test("responses record which observation produced them", async () => {
  const timedOut = {
    outcome: "timed_out",
    submission_id: "submission-1",
    acknowledged: true,
    prompt_delivery: "started",
    agents: [busyRow()],
  };
  const h = harness([
    spawned,
    ready(),
    timedOut,
    completed({
      background_tasks: ["worker-1"],
    }),
    { ...ready(), message: "Final answer" },
  ]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "timed_out",
  );
  equal(h.calls[1].state?.observedVia, "launch");
  equal(h.calls[2].state?.observedVia, "startup");
  equal(h.records.get("state")?.observedVia, "prompt");
  await resumeAgent(h.context, h.dependencies);
  equal(h.calls[4].state?.observedVia, "submission");
  equal(h.records.get("state")?.observedVia, "idle");

  const launch = harness([
    new Error("lost reply"),
    { ...spawned, launch: receipt("server-test.submission-1") },
    new Error("lost startup"),
  ]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, launch.context, launch.dependencies),
    "lost reply",
  );
  await rejects(
    () => resumeAgent(launch.context, launch.dependencies),
    "lost startup",
  );
  equal(launch.calls[2].state?.observedVia, "launch_status");

  const legacy = structuredClone(h.records.get("state")!);
  delete legacy.observedVia;
  delete legacy.cleanupRefusal;
  equal(AgentStateSchema.parse(legacy).observedVia, undefined);
  let strict = false;
  try {
    AgentStateSchema.parse({ ...legacy, observation: "prompt" });
  } catch {
    strict = true;
  }
  assert(strict, "AgentStateSchema must stay strict");
});

Deno.test("launch preflight transport failures save no launch intent and retry as a first launch", async () => {
  const control = { control: { session: "dev", paneId: "terminal_1" } };
  const updating = harness([{
    code: 1,
    stdout: "",
    stderr: "This session is updating Yinz; retry after it finishes",
  }], control);
  let error: unknown;
  try {
    await runAgent(
      { prompt: "Fix it" },
      updating.context,
      updating.dependencies,
    );
  } catch (caught) {
    error = caught;
  }
  assert(error instanceof PreflightTransportError, String(error));
  equal(
    error.message,
    "Launch preflight transport failure (list-panes): Cannot resolve control pane: This session is updating Yinz; retry after it finishes; launch was not sent",
  );
  let state = AgentStateSchema.parse(updating.records.get("state"));
  equal(state.outcome, "preflight_transport");
  equal(state.phase, "preflight");
  equal(state.launchId, undefined);
  assert(updating.calls.every((call) => !call.args.includes("spawn")));
  updating.replies.push(
    [{ id: 1, is_plugin: false, tab_id: 0 }],
    spawned,
    ready(),
    completed(),
  );
  await recoverAgent(
    { prompt: "Fix it" },
    updating.context,
    updating.dependencies,
  );
  equal(updating.calls.filter((call) => call.args.includes("spawn")).length, 1);
  equal(updating.records.get("state")?.phase, "completed");

  const invalidPanes = harness([{ code: 0, stdout: "", stderr: "" }], control);
  await rejects(
    () =>
      runAgent(
        { prompt: "Fix it" },
        invalidPanes.context,
        invalidPanes.dependencies,
      ),
    "Launch preflight transport failure (list-panes): invalid JSON (exit 0)",
  );
  equal(invalidPanes.records.get("state")?.outcome, "preflight_transport");
  // A retry that fails for another reason does not keep the stale outcome.
  invalidPanes.replies.push([{ id: 2, is_plugin: false, tab_id: 0 }]);
  await rejects(
    () =>
      recoverAgent(
        { prompt: "Fix it" },
        invalidPanes.context,
        invalidPanes.dependencies,
      ),
    "Cannot resolve control pane terminal_1 in session dev",
  );
  state = AgentStateSchema.parse(invalidPanes.records.get("state"));
  equal(state.outcome, undefined);
  equal(state.phase, "preflight");

  let support: CommandResult | undefined = { code: 0, stdout: "", stderr: "" };
  const emptySupport = harness([spawned, ready(), completed()]);
  const run = emptySupport.dependencies.run;
  emptySupport.dependencies.run = (args, stdin, signal) =>
    args[3] === "launch-support" && support
      ? Promise.resolve(support)
      : run(args, stdin, signal);
  await rejects(
    () =>
      runAgent(
        { prompt: "Fix it" },
        emptySupport.context,
        emptySupport.dependencies,
      ),
    "Launch preflight transport failure (launch-support): invalid JSON (exit 0)",
  );
  state = AgentStateSchema.parse(emptySupport.records.get("state"));
  equal(state.outcome, "preflight_transport");
  equal(state.phase, "preflight");
  equal(state.launchId, undefined);
  equal(emptySupport.calls.length, 0);

  // A valid reply from an older server is not a transport failure.
  support = {
    code: 0,
    stdout: JSON.stringify({ outcome: "ok", output: "agent-launch" }),
    stderr: "",
  };
  await rejects(
    () =>
      recoverAgent(
        { prompt: "Fix it" },
        emptySupport.context,
        emptySupport.dependencies,
      ),
    "agent-launch-transaction-v2 is required; launch was not sent",
  );
  equal(emptySupport.records.get("state")?.outcome, undefined);
  equal(emptySupport.calls.length, 0);

  support = undefined;
  await recoverAgent(
    { prompt: "Fix it" },
    emptySupport.context,
    emptySupport.dependencies,
  );
  equal(
    emptySupport.calls.filter((call) => call.args.includes("spawn")).length,
    1,
  );
  equal(emptySupport.records.get("state")?.phase, "completed");
});

Deno.test("confirm_stopped freshly observes a completed worker without changing its state", async () => {
  const busy = { ...agent(), agent: { ...agent().agent, state: "busy" } };
  const cases: [string, Reply[], string | undefined, string | undefined][] = [
    ["idle", [[{ id: 7, is_plugin: false }], ready()], undefined, "ok"],
    [
      "unconsumed input",
      [[{ id: 7, is_plugin: false }], {
        outcome: "ok",
        agents: [{
          ...agent(),
          ready: false,
          not_ready_reason: "unconsumed_input",
        }],
      }],
      undefined,
      "ok",
    ],
    [
      "busy",
      [[{ id: 7, is_plugin: false }], { outcome: "ok", agents: [busy] }],
      'Completed worker is not stopped: agent state is "busy", expected idle',
      "ok",
    ],
    [
      "background",
      [[{ id: 7, is_plugin: false }], {
        ...ready(),
        background_tasks: ["job"],
      }],
      "background tasks are running: job",
      "ok",
    ],
    [
      "pending writes",
      [[{ id: 7, is_plugin: false }], {
        outcome: "ok",
        agents: [{ ...agent(), not_ready_reason: "pending_submission" }],
      }],
      "not ready: pending_submission",
      "ok",
    ],
    [
      "conversation changed",
      [[{ id: 7, is_plugin: false }], ready("replacement")],
      "conversation changed",
      "ok",
    ],
    [
      "failed status",
      [[{ id: 7, is_plugin: false }], { outcome: "target_changed" }],
      "Agent observation failed: target_changed",
      "target_changed",
    ],
    [
      // A warped pane or an orphaned supervisor is absent too, so absence is
      // not stop evidence.
      "pane absent",
      [[{ id: 8, is_plugin: false }, { id: 7, is_plugin: true }]],
      "Pane terminal_7 is not listed in session dev; it may have moved to another session or outlived its server, so the behavior cannot observe whether the completed worker stopped",
      undefined,
    ],
    [
      "list-panes failure",
      [{ code: 1, stdout: "", stderr: "no session" }],
      "Cannot list panes in session dev; the behavior cannot observe whether the completed worker stopped",
      undefined,
    ],
    [
      "malformed listing",
      [{ code: 0, stdout: "not json", stderr: "" }],
      "cannot observe whether the completed worker stopped",
      undefined,
    ],
  ];
  for (const [name, replies, error, observed] of cases) {
    const h = harness([spawned, ready(), completed()]);
    await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
    const before = structuredClone(h.records.get("state"));
    const result = structuredClone(h.records.get("result"));
    const calls = h.calls.length;
    const writes = h.writes.length;
    h.replies.push(...replies);
    if (error) {
      await rejects(
        () => confirmStoppedAgent(h.context, h.dependencies),
        error,
      );
    } else await confirmStoppedAgent(h.context, h.dependencies);
    // Only the observation resource may change; no lastError or failureKind.
    equal(h.records.get("state"), before);
    equal(h.records.get("result"), result);
    equal(
      [...new Set(h.writes.slice(writes).map((w) => w.name))],
      observed ? ["observation"] : [],
    );
    assert(h.replies.length === 0, `${name}: unused replies`);
    equal(h.calls[calls].args, [
      "--session",
      "dev",
      "action",
      "list-panes",
      "--json",
    ]);
    equal(h.records.get("observation")?.outcome, observed);
    // An unobservable stop makes no status call after the listing.
    if (!observed) equal(h.calls.length, calls + 1);
    if (observed === "ok" || observed === "target_changed") {
      const status = h.calls[calls + 1].args;
      equal(status.slice(2, 5), ["agent", "status", "terminal_7"]);
      equal(status[status.indexOf("--conversation") + 1], "conversation-1");
    }
  }
});

Deno.test("confirm_stopped refuses a worker that has not completed without observing it", async () => {
  const h = harness([spawned, ready(), completed({ outcome: "timed_out" })]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "",
  );
  const before = structuredClone(h.records.get("state"));
  const calls = h.calls.length;
  await rejects(
    () => confirmStoppedAgent(h.context, h.dependencies),
    'Cannot confirm a stopped worker: phase is "waiting", expected completed or completed_unusable; outcome is "timed_out", expected completed',
  );
  equal(h.records.get("state"), before);
  equal(h.calls.length, calls);
  assert(!h.records.has("observation"));
});

Deno.test("discard predicates match the shared fixture", async () => {
  const cases = JSON.parse(
    await Deno.readTextFile(
      new URL(
        "../../../scripts/issue_lifecycle/unit/fixtures/discard_cases.json",
        import.meta.url,
      ),
    ),
  ) as {
    name: string;
    child: unknown;
    expected: {
      rejectedLaunch: boolean;
      terminalFailure: boolean;
      completedWorker: boolean;
    };
  }[];
  equal(cases.map((c) => c.name), [
    "v2 rejected",
    "v2 running",
    "legacy structured rejection",
    "legacy rejection with spawned pane",
    "acknowledged failed",
    "not_sent timed_out",
    "acknowledged timed_out",
    "completed",
    "completed with background",
    "interrupted",
  ]);
  for (const { name, child, expected } of cases) {
    // Every child is a complete, valid persisted state.
    const state = AgentStateSchema.parse(child);
    equal(state, child);
    const actual = {
      rejectedLaunch: isRejectedLaunch(state),
      terminalFailure: isTerminalFailure(state),
      completedWorker: completedWorkerProblems(state).length === 0,
    };
    assert(
      JSON.stringify(actual) === JSON.stringify(expected),
      `${name}: ${JSON.stringify(actual)} != ${JSON.stringify(expected)}`,
    );
    // The problem lists are the predicates' only source of truth.
    equal(rejectedLaunchProblems(state).length === 0, actual.rejectedLaunch);
    equal(terminalFailureProblems(state).length === 0, actual.terminalFailure);
  }
});

/** Answer launch-support with this report instead of the shared fixture. */
function reportKinds(
  h: ReturnType<typeof harness>,
  prompt_kinds: string[] | null | undefined,
) {
  const run = h.dependencies.run;
  h.dependencies.run = (args, stdin, signal) =>
    args[3] === "launch-support"
      ? Promise.resolve({
        code: 0,
        stdout: JSON.stringify({ ...launchSupport, prompt_kinds }),
        stderr: "",
      })
      : run(args, stdin, signal);
}

Deno.test("a registered plugin agent completes a task with its model and effort", async () => {
  const h = harness([
    spawned,
    ready("echo-1", "echo-agent"),
    completed({ agents: [agent("echo-1", "echo-agent")] }),
  ], { kind: "echo-agent", model: "echo-large", effort: "deep" });
  reportKinds(h, ["claude", "echo-agent"]);
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  const launch = h.calls[0].args;
  for (
    const [flag, value] of [
      ["--kind", "echo-agent"],
      ["--model", "echo-large"],
      ["--effort", "deep"],
    ]
  ) equal(launch[launch.indexOf(flag) + 1], value);
  equal(h.records.get("result")?.kind, "echo-agent");
  equal(h.records.get("result")?.conversationId, "echo-1");
});

Deno.test("a plugin kind without reported prompt support is refused before any spawn", async () => {
  for (
    const [kinds, message] of [
      [["claude", "other"], "available kinds: claude, other"],
      [[], "available kinds: none"],
      [undefined, "update Yinz and restart the session"],
      [null, "update Yinz and restart the session"],
    ] as const
  ) {
    const h = harness([], { kind: "echo-agent" });
    reportKinds(h, kinds && [...kinds]);
    await rejects(
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      message,
    );
    equal(h.calls.length, 0);
    equal(h.writes, []);
  }
});

Deno.test("a refused or unchecked plugin kind leaves the task name free for a corrected run", async () => {
  const h = harness([
    spawned,
    ready("echo-1", "echo-agent"),
    completed({ agents: [agent("echo-1", "echo-agent")] }),
  ], { kind: "echo-agnet" });
  const run = h.dependencies.run;
  h.dependencies.run = () =>
    Promise.resolve({ code: 1, stdout: "", stderr: "no session named dev" });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "no session named dev",
  );
  h.dependencies.run = run;
  reportKinds(h, ["claude", "echo-agent"]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    'Agent kind "echo-agnet" is not registered with prompt support',
  );
  equal(h.writes, []);
  h.context.globalArgs = { ...h.context.globalArgs, kind: "echo-agent" };
  await runAgent({ prompt: "Fix it" }, h.context, h.dependencies);
  equal(h.records.get("result")?.kind, "echo-agent");
});

Deno.test("a lifecycle worker keeps its preflight state when its plugin kind is refused, and resume checks again", async () => {
  const h = harness([], {
    kind: "echo-agent",
    control: { session: "dev", paneId: "terminal_1", paneRef: "control-ref" },
  });
  reportKinds(h, ["claude"]);
  for (
    const attempt of [
      () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
      () => resumeAgent(h.context, h.dependencies),
    ]
  ) {
    await rejects(attempt, "is not registered with prompt support");
    const state = AgentStateSchema.parse(h.records.get("state"));
    equal(state.phase, "preflight");
    equal(state.launchId, undefined);
    equal(h.calls.length, 0);
  }
});

Deno.test("agent kinds follow Yinz's syntax and keep every built-in selection", () => {
  const parse = (kind: string) =>
    AgentConfigSchema.safeParse({ session: "dev", kind, cwd: "/work" }).success;
  for (
    const kind of ["claude", "codex", "muse", "pi", "agy", "a", "my_agent-2"]
  ) assert(parse(kind), kind);
  for (const kind of ["", "Echo", "a b", "echo\n", "é", "a".repeat(33)]) {
    assert(!parse(kind), kind);
  }
});

Deno.test("checking a worker kind is read-only and leaves built-in kinds alone", async () => {
  const calls: string[][] = [];
  const answer = (value: Partial<CommandResult>) => (args: string[]) => {
    calls.push(args);
    return Promise.resolve({ code: 0, stdout: "", stderr: "", ...value });
  };
  const kinds = answer({
    stdout: JSON.stringify({ ...launchSupport, prompt_kinds: ["echo"] }),
  });
  for (const kind of ["claude", "codex", "muse", "pi", "agy"]) {
    await checkWorkerKind(kind, undefined, undefined, kinds);
    await checkWorkerKind(kind, "dev", undefined, kinds);
  }
  equal(calls, []);
  await checkWorkerKind("echo", "dev", undefined, kinds);
  equal(calls, [["--session", "dev", "agent", "launch-support", "--json"]]);
  await rejects(
    () => checkWorkerKind("absent", "dev", undefined, kinds),
    'Agent kind "absent" is not registered with prompt support in session dev',
  );
  await rejects(
    () => checkWorkerKind("echo", undefined, undefined, kinds),
    "a running Yinz session must confirm it; run from a Yinz pane or supply the control session",
  );
  await rejects(
    () =>
      checkWorkerKind(
        "echo",
        "dev",
        undefined,
        answer({ code: 1, stderr: "no session named dev" }),
      ),
    "no session named dev",
  );
  await rejects(
    () =>
      checkWorkerKind(
        "echo",
        "dev",
        undefined,
        answer({ stdout: JSON.stringify(launchSupport) }),
      ),
    "does not report which agent kinds accept prompts",
  );
});

Deno.test("only a plugin agent without a conversation gets the startup reporting hint", async () => {
  const hint =
    ". A plugin agent must report a conversation at startup, before its first prompt";
  for (
    const [kind, outcome, conversationId, hinted] of [
      ["echo-agent", "status_unavailable", undefined, true],
      ["echo-agent", "status_unavailable", "echo-1", false],
      ["echo-agent", "timed_out", undefined, false],
      ["claude", "status_unavailable", undefined, false],
      ["muse", "status_unavailable", undefined, false],
    ] as const
  ) {
    const h = harness([{ outcome }], { kind });
    h.records.set("state", {
      config: h.context.globalArgs,
      prompt: "Fix it",
      promptDigest: await promptDigest("Fix it"),
      phase: "spawned",
      paneId: "terminal_7",
      conversationId,
      backgroundTasks: [],
      createdAt: "2026-11-03T12:00:00.000Z",
      updatedAt: "2026-11-03T12:00:00.000Z",
    });
    let message = "";
    try {
      await resumeAgent(h.context, h.dependencies);
    } catch (error) {
      message = (error as Error).message;
    }
    equal(
      message,
      `Agent startup is not ready: ${outcome}${hinted ? hint : ""}`,
    );
    equal(h.records.get("state")?.outcome, outcome);
    assert(!h.calls.some((call) => call.args.includes("prompt")));
  }
});

Deno.test("Yinz's provisional readiness, not the kind, decides whether the first prompt starts the conversation", async () => {
  const waiting = (kind: string, provisional: boolean) => ({
    outcome: "ok",
    agents: [{
      ...agent("", kind),
      readiness: { provisional_lifecycle: provisional },
    }],
  });
  const agents = [agent("echo-1", "echo-agent")];
  const h = harness([
    spawned,
    waiting("echo-agent", true),
    completed({
      agents,
      outcome: "needs_input",
      acknowledged: true,
      turn_id: "1",
    }),
    completed({ agents, acknowledged: true, turn_id: "1" }),
  ], { kind: "echo-agent" });
  reportKinds(h, ["echo-agent"]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    "needs_input",
  );
  // Saved with the submission intent, before the prompt is sent.
  equal(h.calls[2].state?.phase, "submitting");
  equal(h.calls[2].state?.bindsOnFirstPrompt, true);
  equal(h.records.get("state")?.conversationId, "echo-1");
  await resumeAgent(h.context, h.dependencies);
  equal(h.records.get("result")?.conversationId, "echo-1");

  const muse = harness([hooks, spawned, waiting("muse", false)], {
    kind: "muse",
  });
  await rejects(
    () => runAgent({ prompt: "Fix it" }, muse.context, muse.dependencies),
    "conversation to guard",
  );
  equal(muse.calls.length, 3);
});

Deno.test("a saved submission without a first-prompt decision keeps the Muse and AGY behavior", async () => {
  for (const [kind, binds] of [["muse", true], ["agy", true], ["pi", false]]) {
    const agents = [agent("first", kind as string)];
    const h = harness([
      completed({
        agents,
        outcome: "needs_input",
        acknowledged: true,
        turn_id: "1",
      }),
    ], { kind });
    h.records.set("state", {
      config: h.context.globalArgs,
      prompt: "Fix it",
      promptDigest: await promptDigest("Fix it"),
      phase: "submitting",
      paneId: "terminal_7",
      submissionId: "submission-1",
      backgroundTasks: [],
      createdAt: "2026-11-03T12:00:00.000Z",
      updatedAt: "2026-11-03T12:00:00.000Z",
    });
    await rejects(
      () => resumeAgent(h.context, h.dependencies),
      "needs_input",
    );
    equal(h.records.get("state")?.conversationId, binds ? "first" : undefined);
  }
});

Deno.test("a rejected launch shows Yinz's message, also after a lost response", async () => {
  const message = 'echo-agent does not support effort "deep"; accepted: low';
  const h = harness([{ outcome: "rejected", message }], {
    kind: "echo-agent",
    effort: "deep",
  });
  reportKinds(h, ["echo-agent"]);
  await rejects(
    () => runAgent({ prompt: "Fix it" }, h.context, h.dependencies),
    `Agent launch rejected: invalid_request: ${message}; process not_started`,
  );
  equal(h.records.get("state")?.phase, "launch_rejected");
  assert(String(h.records.get("state")?.lastError).includes(message));
  // launch-status repeats the receipt without the message.
  const state = AgentStateSchema.parse(h.records.get("state"));
  h.records.set("state", {
    ...state,
    phase: "launching",
    launchReceipt: undefined,
  });
  h.replies.push({ outcome: "rejected", launch: state.launchReceipt });
  await rejects(() => resumeAgent(h.context, h.dependencies), message);
});
