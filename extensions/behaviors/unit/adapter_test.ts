import { join } from "node:path";
import { behavior } from "../issue_lifecycle.ts";
import {
  agendaCommand,
  codeReviewFingerprint,
  createState,
  digestIssue,
  type LifecycleState,
  reviewFingerprint,
  transition,
} from "../_lib/lifecycle.ts";
import {
  createAgentMethods,
  defaultDependencies,
  type IssueAgentContext,
} from "../_lib/issue_agents.ts";
import { DriverSchema, HandoffSchema } from "../_lib/issue_driver.ts";
import {
  type Context,
  EventSchema,
  gitOperation,
  GitOperationError,
  inspect,
  issueName,
  loadState,
  normalizeFailure,
  normalizeReceipt,
  saveState,
  withIssue,
} from "../_lib/runtime.ts";

function withUx(state: LifecycleState): LifecycleState {
  return transition(state, "review_ux", {
    planVersion: state.plan!.version,
    commit: state.codeReview!.commit,
    assessment: {
      impact: "no_material_impact",
      summary: "Fixture caller behavior and command output remain unchanged.",
      assessedPaths: ["src/lib.rs: affected caller and repeat command use"],
      limitations: ["Source-based fixture assessment"],
    },
    findings: [],
  });
}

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
  fn: () => unknown,
  message: string,
): Promise<void> {
  try {
    await fn();
  } catch (error) {
    assert(
      error instanceof Error && error.message.includes(message),
      String(error),
    );
    return;
  }
  throw new Error(`Expected rejection containing: ${message}`);
}

const issue = {
  workspace: "default",
  itemId: 85,
  text: "Fix behavior",
  note: "Acceptance criteria",
  digest: "d".repeat(64),
};

function fakeContext(repoDir: string, initial: unknown = null) {
  const resources = new Map<string, unknown>([["state", initial]]);
  const writes: {
    spec: string;
    name: string;
    value: Record<string, unknown>;
  }[] = [];
  const files = new Map<string, { spec: string; text: string }>();
  const controller = new AbortController();
  const context: Context = {
    repoDir,
    modelId: "test-behavior",
    definition: { name: "issue-default-85" },
    globalArgs: { workspace: "default", itemId: 85 },
    signal: controller.signal,
    logger: { info() {} },
    readResource: (name) => Promise.resolve(resources.get(name) ?? null),
    writeResource: (spec, name, value) => {
      writes.push({ spec, name, value });
      resources.set(name, value);
      return Promise.resolve({ name });
    },
    createFileWriter: (spec, name) => ({
      writeStream: async (stream) => {
        files.set(name, { spec, text: await new Response(stream).text() });
        return { name };
      },
    }),
  };
  return { context, controller, resources, writes, files };
}

async function git(cwd: string, ...args: string[]): Promise<void> {
  const result = await new Deno.Command("git", {
    cwd,
    args,
    stdin: "null",
    stdout: "piped",
    stderr: "piped",
  }).output();
  assert(result.success, new TextDecoder().decode(result.stderr));
}

async function tempRepo(): Promise<string> {
  const repo = await Deno.makeTempDir({ prefix: "yinz-lifecycle-adapter-" });
  try {
    await git(repo, "init", "--initial-branch=main");
    await git(
      repo,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "--allow-empty",
      "-m",
      "Fixture",
    );
    const helper = join(repo, "scripts", "issue_lifecycle");
    await Deno.mkdir(helper, { recursive: true });
    // The Git helper runs from the disposable checkout. Keep its Python version.
    await Deno.copyFile(
      new URL("../../../.tool-versions", import.meta.url),
      join(repo, ".tool-versions"),
    );
    await Deno.copyFile(
      new URL("../../../scripts/issue_lifecycle/git_ops.py", import.meta.url),
      join(helper, "git_backend.py"),
    );
    for (const module of ["config", "merge_queue", "resources", "workspace"]) {
      await Deno.copyFile(
        new URL(
          `../../../scripts/issue_lifecycle/${module}.py`,
          import.meta.url,
        ),
        join(helper, `${module}.py`),
      );
    }
    // Stub only the external vault command; exercise the real resolver and Git helper.
    const bin = join(repo, "vault-bin");
    await Deno.mkdir(bin);
    await Deno.writeTextFile(join(repo, "vault-workspace"), "default");
    await Deno.writeTextFile(
      join(bin, "swamp"),
      `#!/usr/bin/env python3\nimport json, pathlib, sys\nassert sys.argv[1:6] == ["vault", "read-secret", "default", "AGENDA_WORKSPACE", "--force"]\nprint(json.dumps({"value": pathlib.Path(${
        JSON.stringify(join(repo, "vault-workspace"))
      }).read_text()}))\n`,
    );
    await Deno.chmod(join(bin, "swamp"), 0o755);
    await Deno.writeTextFile(
      join(helper, "git_ops.py"),
      // Fixture checks must not queue for, or occupy, this user's live slots.
      `import os, runpy\nos.environ["YINZ_LIFECYCLE_RESOURCES"] = "off"\nos.environ["PATH"] = ${
        JSON.stringify(bin)
      } + os.pathsep + os.environ["PATH"]\nrunpy.run_path(${
        JSON.stringify(join(helper, "git_backend.py"))
      }, run_name="__main__")\n`,
    );
    // Real verifications in these fixtures run neither cargo baseline checks nor the probe.
    await Deno.mkdir(join(repo, ".yinz"));
    await Deno.writeTextFile(
      join(repo, ".yinz", "issue-lifecycle.json"),
      JSON.stringify({
        verification: { baselineChecks: [], rebaseProbe: false },
      }),
    );
    await git(repo, "add", ".");
    await git(
      repo,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "commit",
      "-m",
      "Fixture helpers",
    );
    return repo;
  } catch (error) {
    await Deno.remove(repo, { recursive: true });
    throw error;
  }
}

Deno.test("adapter resource writes use declared names and round-trip identity", async () => {
  const fixture = fakeContext("/unused");
  const state = createState(issue);
  const result = await saveState(fixture.context, "start", state);
  equal(fixture.writes.map(({ spec }) => spec), ["event", "state"]);
  assert(fixture.writes[0].name.startsWith("event-"));
  EventSchema.parse(fixture.writes[0].value);
  equal(fixture.writes[1].name, "state");
  equal(
    result.dataHandles.map(({ name }) => name),
    fixture.writes.map(({ name }) => name),
  );
  equal(await loadState(fixture.context), state);
  fixture.resources.set("state", { ...state, issue: { ...issue, itemId: 86 } });
  await rejects(() => loadState(fixture.context), "identity does not match");
  fixture.resources.set("state", null);
  await rejects(() => loadState(fixture.context), "Invalid input");
});

Deno.test("closeout adapter retains busy metadata and exact progress from the foreground helper", async () => {
  const repo = await Deno.makeTempDir({
    prefix: "yinz-closeout-busy-adapter-",
  });
  try {
    const helper = join(repo, "scripts", "issue_lifecycle");
    await Deno.mkdir(helper, { recursive: true });
    await Deno.writeTextFile(
      join(helper, "git_ops.py"),
      `import json, sys
request = json.load(sys.stdin)
assert request["failIfBusy"] is True
print(json.dumps(request["fixtureReply"]))
print("lock busy", file=sys.stderr, flush=True)
sys.exit(1)
`,
    );
    const { context } = fakeContext(repo);
    for (const action of ["closeout-preview", "closeout-cleanup"]) {
      const reply = {
        error:
          "Optional closeout deferred: worktree ownership lock is busy; retry resume-closeout",
        code: "lock_busy",
        stage: action,
        lock: "worktree ownership",
        ...(action === "closeout-cleanup"
          ? {
            closeout: {
              cleanupId: "original",
              worktree: "removed",
              branch: "deleting",
            },
          }
          : {}),
      };
      try {
        await gitOperation(context, {
          action,
          failIfBusy: true,
          fixtureReply: reply,
        });
        throw new Error("Expected a non-success busy response");
      } catch (error) {
        assert(error instanceof GitOperationError, String(error));
        equal(error.result, reply);
        equal(error.message, reply.error);
      }
    }
    // Deno resource/operation sanitizers verify every helper and pipe is reaped.
  } finally {
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("summarize completes without requesting cleanup", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const state = createState({ ...issue, digest: await digestIssue(issue) });
    state.phase = "merged";
    state.receipt = {
      attemptId: "a6da10b0-c980-4b82-b920-640238095f1a",
      originalCommit: "a".repeat(40),
      rebasedCommit: "b".repeat(40),
      mergedCommit: "b".repeat(40),
      baseCommit: "c".repeat(40),
      worktree: repo,
      branch: "fixture",
      ciStatus: "passed",
      mergedAt: "2026-11-09T12:00:00.000Z",
    };
    const raw = {
      ...state.receipt,
      status: "merged",
      issueKey: "default/85",
      issueDigest: state.issue.digest,
      ci: { status: "passed", command: ["cargo", "x", "ci", "check"] },
    };
    await Deno.writeTextFile(
      join(repo, "scripts", "issue_lifecycle", "git_ops.py"),
      `import json, sys
request = json.load(sys.stdin)
action = request["action"]
if action == "agenda-workspace":
    result = {"workspace": "default"}
elif action == "inspect":
    result = {"commonDir": ${JSON.stringify(join(repo, ".git"))}, "worktree": ${
        JSON.stringify(repo)
      }, "branch": "fixture", "head": "${"a".repeat(40)}", "main": "${
        "b".repeat(40)
      }", "clean": True}
elif action == "receipt":
    assert "failIfBusy" not in request
    result = json.loads(${JSON.stringify(JSON.stringify(raw))})
else:
    raise AssertionError(request)
print(json.dumps(result))
`,
    );
    const agendaItem = {
      id: 85,
      kind: "task",
      text: issue.text,
      note: issue.note,
      status: "done",
      completed: true,
      blocked: false,
      discarded_at: null,
      assignments: [],
    };
    const bin = join(repo, "vault-bin");
    await Deno.writeTextFile(
      join(bin, "agenda"),
      `#!/usr/bin/env python3
import json, sys
assert sys.argv[1:6] in (["--workspace", "default", "--json", "item", "show"], ["--workspace", "default", "--json", "item", "done"])
item = json.loads(${JSON.stringify(JSON.stringify(agendaItem))})
result = {"schema_version": 1, "item": item} if sys.argv[5] == "show" else {"schema_version": 1, "items": [item], "completion": {"completed": 1, "reopened": 0, "created": 0, "created_items": []}}
print(json.dumps(result))
`,
    );
    await Deno.chmod(join(bin, "agenda"), 0o755);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo, state);
    const before = await loadState(fixture.context);
    await behavior.methods.summarize.execute(
      { outcomeMet: true, summary: "Delivered" },
      fixture.context,
    );
    const completed = await loadState(fixture.context);
    equal(completed.phase, "done");
    equal(completed.receipt, before.receipt);
    equal(completed.outcome, { outcomeMet: true, summary: "Delivered" });
    assert(!completed.closeout);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("summarize files each follow-up as its own Agenda item exactly once, retrying by marker", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const state = createState({ ...issue, digest: await digestIssue(issue) });
    state.phase = "merged";
    state.receipt = {
      attemptId: "a6da10b0-c980-4b82-b920-640238095f1a",
      originalCommit: "a".repeat(40),
      rebasedCommit: "b".repeat(40),
      mergedCommit: "b".repeat(40),
      baseCommit: "c".repeat(40),
      worktree: repo,
      branch: "fixture",
      ciStatus: "passed",
      mergedAt: "2026-11-09T12:00:00.000Z",
    };
    const followUp = {
      finding: {
        issue: "default/85",
        role: "review_code" as const,
        reviewFingerprint: "f".repeat(64),
        findingId: "nit",
      },
      issueDigest: state.issue.digest,
      commit: "a".repeat(40),
      detail: {
        id: "nit",
        severity: "low" as const,
        description: "Helper name is unclear",
        affectedPaths: ["src/lib.rs"],
        evidence: ["src/lib.rs:4"],
      },
    };
    state.reviewFollowUps = [
      followUp,
      // Raised to blocking, then accepted: not a follow-up any more.
      {
        ...followUp,
        finding: { ...followUp.finding, findingId: "raised" },
        detail: { ...followUp.detail, id: "raised", severity: "medium" },
      },
    ];
    const raw = {
      ...state.receipt,
      status: "merged",
      issueKey: "default/85",
      issueDigest: state.issue.digest,
      ci: { status: "passed", command: ["cargo", "x", "ci", "check"] },
    };
    await Deno.writeTextFile(
      join(repo, "scripts", "issue_lifecycle", "git_ops.py"),
      `import json, sys
request = json.load(sys.stdin)
action = request["action"]
if action == "receipt":
    result = json.loads(${JSON.stringify(JSON.stringify(raw))})
elif action == "closeout-receipt":
    print(json.dumps({"error": "No closeout in this fixture"}))
    sys.exit(1)
elif action == "agenda-workspace":
    result = {"workspace": "default"}
elif action == "inspect":
    result = {"commonDir": ${JSON.stringify(join(repo, ".git"))}, "worktree": ${
        JSON.stringify(repo)
      }, "branch": "fixture", "head": "${"a".repeat(40)}", "main": "${
        "b".repeat(40)
      }", "clean": True}
else:
    raise AssertionError(request)
print(json.dumps(result))
`,
    );
    const issueItem = {
      id: 85,
      kind: "task",
      text: issue.text,
      note: issue.note,
      status: "done",
      completed: true,
      blocked: false,
      discarded_at: null,
      assignments: [],
    };
    const store = join(repo, "agenda-store.json");
    const log = join(repo, "agenda-log.json");
    await Deno.writeTextFile(store, "[]");
    await Deno.writeTextFile(log, "[]");
    const parentPatch = join(repo, "parent-patch.json");
    await Deno.writeTextFile(parentPatch, "{}");
    const bin = join(repo, "vault-bin");
    await Deno.writeTextFile(
      join(bin, "agenda"),
      `#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
store, log = ${JSON.stringify(store)}, ${JSON.stringify(log)}
calls = json.load(open(log)); calls.append(args); json.dump(calls, open(log, "w"))
items = json.load(open(store))
assert args[:3] == ["--workspace", "default", "--json"], args
issue = json.loads(${JSON.stringify(JSON.stringify(issueItem))})
issue.update(json.load(open(${JSON.stringify(parentPatch)})))
if args[3:5] == ["item", "show"]:
    if args[5] != "85":
        found = next((item for item in items if str(item["id"]) == args[5]), None)
        if found is None:
            print(json.dumps({"error": {"code": "operation_failed", "message": f"Item {args[5]} does not exist"}}), file=sys.stderr)
            sys.exit(1)
        issue.update(found)
    print(json.dumps({"schema_version": 1, "item": issue}))
elif args[3:5] == ["item", "done"]:
    print(json.dumps({"schema_version": 1, "items": [issue], "completion": {"completed": 1, "reopened": 0, "created": 0, "created_items": []}}))
elif args[3:5] == ["item", "list"]:
    assert args[5] == "--search" and args[7:] == ["--status", "all"], args
    found = [i for i in items if args[6] in i["note"]]
    print(json.dumps({"schema_version": 1, "items": found, "offset": 0, "total": len(found)}))
elif args[3:5] == ["link", "list"]:
    if not items or os.path.exists(${
        JSON.stringify(join(repo, "link-failure"))
      }):
        sys.exit("link lookup failed")
    assert args[5:] == ["--item", str(items[0]["id"]), "--kind", "related"]
    if os.path.exists(${JSON.stringify(join(repo, "edit-during-filing"))}):
        json.dump({"text": "Changed"}, open(${
        JSON.stringify(parentPatch)
      }, "w"))
    print(json.dumps({"links": items[0].get("links", [])}))
elif args[3:5] == ["link", "add"]:
    assert args[5:] == ["85", str(items[0]["id"]), "--kind", "related"]
    assert "links" not in items[0]
    items[0]["links"] = [{"kind": "related", "source": 85, "target": items[0]["id"]}]
    json.dump(items, open(store, "w"))
    if items[0]["id"] == 200:
        sys.exit(1)  # Committed link, lost reply.
    print(json.dumps({"links": items[0]["links"]}))
elif args[3:5] == ["item", "add"]:
    assert args[6] == "--note", args
    item = {"id": 201 if os.path.exists(${
        JSON.stringify(join(repo, "purged"))
      }) else 200, "kind": "task", "text": args[5], "note": args[7]}
    items.append(item); json.dump(items, open(store, "w"))
    # The first add is created but its reply is lost.
    if os.path.exists(${JSON.stringify(join(repo, "lose-reply"))}):
        os.remove(${JSON.stringify(join(repo, "lose-reply"))})
        sys.exit(1)
    print(json.dumps({"schema_version": 1, "item": item}))
else:
    raise AssertionError(args)
`,
    );
    await Deno.chmod(join(bin, "agenda"), 0o755);
    await Deno.writeTextFile(join(repo, "lose-reply"), "");
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo, state);
    const summary = { outcomeMet: true as const, summary: "Delivered" };
    const summarize = () =>
      behavior.methods.summarize.execute(summary, fixture.context);
    for (
      const [patch, message] of [
        [{ text: "Changed" }, "description changed"],
        [{ status: "cancelled", completed: false }, "cancelled"],
      ] as const
    ) {
      await Deno.writeTextFile(parentPatch, JSON.stringify(patch));
      await rejects(summarize, message);
    }
    assert(
      JSON.parse(await Deno.readTextFile(log)).every((args: string[]) =>
        args[4] === "show"
      ),
    );
    equal(fixture.writes, []);
    await Deno.writeTextFile(parentPatch, "{}");
    await rejects(
      () => behavior.methods.summarize.execute(summary, fixture.context),
      "Agenda exited 1",
    );
    const interrupted = await loadState(fixture.context);
    equal(interrupted.phase, "merged");
    equal(interrupted.reviewFollowUps![0].agendaItem?.status, "creating");
    await rejects(
      () => behavior.methods.summarize.execute(summary, fixture.context),
      "Agenda exited 1",
    );
    const linked = await loadState(fixture.context);
    equal(linked.phase, "merged");
    equal(linked.reviewFollowUps![0].agendaItem?.itemId, 200);
    await Deno.writeTextFile(join(repo, "link-failure"), "");
    await rejects(summarize, "link lookup failed");
    equal(
      (await loadState(fixture.context)).reviewFollowUps![0].agendaItem,
      linked.reviewFollowUps![0].agendaItem,
    );
    await Deno.remove(join(repo, "link-failure"));
    await Deno.writeTextFile(join(repo, "edit-during-filing"), "");
    await rejects(summarize, "description changed");
    assert(
      !JSON.parse(await Deno.readTextFile(log)).some((args: string[]) =>
        args[4] === "done"
      ),
    );
    await Deno.remove(join(repo, "edit-during-filing"));
    await Deno.writeTextFile(parentPatch, "{}");
    const { dataHandles } = await behavior.methods.summarize.execute(
      summary,
      fixture.context,
    );
    // Swamp requires a unique output name across all follow-up state writes.
    const names = dataHandles.map((handle) => handle.name);
    equal(names.length, new Set(names).size);
    assert(names.includes("state"));
    const completed = await loadState(fixture.context);
    equal(completed.phase, "done");
    const filed = completed.reviewFollowUps![0].agendaItem!;
    equal(filed.status, "created");
    equal(filed.itemId, 200);
    equal(completed.reviewFollowUps![1].agendaItem, undefined);
    const items = JSON.parse(await Deno.readTextFile(store));
    equal(items.length, 1);
    equal(items[0].text, "Follow-up from #85: code review nit");
    for (
      const text of [
        "Helper name is unclear",
        "Severity: low",
        "Affected paths: src/lib.rs",
        `Marker: ${filed.marker}`,
      ]
    ) assert(items[0].note.includes(text), text);
    const calls = JSON.parse(await Deno.readTextFile(log)) as string[][];
    // The issue item is only read and completed, never edited.
    assert(!calls.some((c) => c[4] === "edit"));
    equal(calls.filter((c) => c[3] === "item" && c[4] === "add").length, 1);
    equal(calls.filter((c) => c[3] === "link" && c[4] === "add").length, 1);
    // A completed summarize files nothing again.
    await behavior.methods.summarize.execute(summary, fixture.context);
    equal(JSON.parse(await Deno.readTextFile(store)).length, 1);
    // Outcome rollback retains the saved ID; purge it and lose the replacement add reply.
    fixture.resources.set("state", { ...linked, outcomeRollback: true });
    await Deno.writeTextFile(store, "[]");
    await Deno.writeTextFile(join(repo, "purged"), "");
    await Deno.writeTextFile(join(repo, "lose-reply"), "");
    await rejects(summarize, "Agenda exited 1");
    equal((await loadState(fixture.context)).reviewFollowUps![0].agendaItem, {
      marker: filed.marker,
      status: "creating",
    });
    await summarize();
    const recovered = await loadState(fixture.context);
    equal(recovered.phase, "done");
    equal(recovered.reviewFollowUps![0].agendaItem?.itemId, 201);
    const replacements = JSON.parse(await Deno.readTextFile(store));
    equal(replacements.length, 1);
    equal(replacements[0].links, [{
      kind: "related",
      source: 85,
      target: 201,
    }]);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("a repeated adopt is a no-op only for the identical record", async () => {
  const repo = await Deno.realPath(await tempRepo());
  const previousPath = Deno.env.get("PATH");
  try {
    Deno.env.set("PATH", `${await stubAgenda(repo)}:${previousPath ?? ""}`);
    const plan = {
      summary: "Repaired behavior",
      steps: [{ id: "fix", description: "Repair", files: [] }],
      testingStrategy: "Focused tests",
      checks: [{ id: "focused", command: ["true"], covers: ["fix"] }],
    };
    const args = {
      request: "Adopt this work",
      worktree: repo,
      branch: "issue-85",
      commit: "a".repeat(40),
      plan,
      focusedChecks: false,
    };
    const { focusedChecks: _focused, ...input } = args;
    const state = transition(
      createState({ ...issue, digest: await digestIssue(issue) }, repo),
      "adopt",
      input,
    );
    const fixture = fakeContext(repo, state);
    const { adopt } = behavior.methods;
    equal(await adopt.execute(args, fixture.context), { dataHandles: [] });
    // An interrupted drive leaves its worker running; the next drive resumes it.
    fixture.resources.set("agent-task", { status: "running" });
    equal(await adopt.execute(args, fixture.context), { dataHandles: [] });
    fixture.resources.delete("agent-task");
    for (
      const changed of [
        { ...args, focusedChecks: true },
        { ...args, plan: { ...plan, summary: "Corrected summary" } },
        { ...args, commit: "b".repeat(40) },
      ]
    ) {
      await rejects(
        () => adopt.execute(changed, fixture.context),
        "already adopted with a different record",
      );
    }
    equal(await loadState(fixture.context), state);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("adopt binds a pending auto-repair request to the adopted plan", async () => {
  const repo = await Deno.realPath(await tempRepo());
  const previousPath = Deno.env.get("PATH");
  try {
    Deno.env.set("PATH", `${await stubAgenda(repo)}:${previousPath ?? ""}`);
    const worktree = join(repo, "adopted-worktree");
    await git(repo, "worktree", "add", "-b", "issue-85", worktree, "main");
    await git(
      worktree,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "commit",
      "--allow-empty",
      "-m",
      "Finished work",
    );
    const state = createState(
      { ...issue, digest: await digestIssue(issue) },
      worktree,
    );
    const fixture = fakeContext(repo, state);
    fixture.resources.set("driver", {
      autoRepair: {
        request: "Repair every blocking finding",
        createdAt: "2026-12-21T00:00:00.000Z",
        issueDigest: state.issue.digest,
        generation: `${state.issue.digest}:0`,
        planVersion: 0,
        rounds: 0,
      },
    });
    const { head } = await inspect(fixture.context, worktree);
    await behavior.methods.adopt.execute({
      request: "Adopt this work",
      worktree,
      branch: "issue-85",
      commit: head,
      plan: {
        summary: "Finished behavior",
        steps: [{ id: "fix", description: "Repair", files: [] }],
        testingStrategy: "Focused tests",
        checks: [{
          id: "focused",
          command: ["test", "-d", "scripts"],
          covers: ["fix"],
        }],
      },
      focusedChecks: false,
    }, fixture.context);
    const saved = await loadState(fixture.context);
    equal(saved.phase, "implementing");
    equal(saved.adoption?.commit, head);
    // Bound before drive runs, so a replacement plan cannot inherit it.
    equal(
      DriverSchema.parse(fixture.resources.get("driver")).autoRepair
        ?.planVersion,
      1,
    );
    equal(
      fixture.writes.map(({ spec }) => spec),
      ["driver", "event", "state"],
    );
    equal(EventSchema.parse(fixture.writes[1].value).action, "adopt");
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("existing lifecycle start resumes without replacing lifecycle state", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    Deno.env.set("PATH", `${await stubAgenda(repo)}:${previousPath ?? ""}`);
    const state = createState(issue);
    const fixture = fakeContext(repo, state);
    const result = await behavior.methods.start.execute({
      workerWorktree: repo,
    }, fixture.context);
    equal(result.dataHandles, []);
    equal(fixture.writes, []);
    fixture.resources.set("state", {});
    await rejects(
      () =>
        behavior.methods.start.execute(
          { workerWorktree: repo },
          fixture.context,
        ),
      "Invalid input",
    );
    equal(fixture.writes, []);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("Agenda commands wait while another process uses the store", async () => {
  const bin = await Deno.makeTempDir();
  const previousPath = Deno.env.get("PATH");
  try {
    const busy = join(bin, "busy");
    await Deno.writeTextFile(
      join(bin, "agenda"),
      `#!/usr/bin/env python3
import pathlib, sys
busy = pathlib.Path(${JSON.stringify(busy)})
if remaining := int(busy.read_text()):
    busy.write_text(str(remaining - 1))
    sys.exit('{"error":{"code":"operation_failed","message":"Cannot lock document (another session may be using it): lock acquisition failed"}}')
sys.exit("Item 7 does not exist") if "7" in sys.argv else print("{}")
`,
    );
    await Deno.chmod(join(bin, "agenda"), 0o755);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    await Deno.writeTextFile(busy, "2");
    equal(await agendaCommand([]), {});
    equal(await Deno.readTextFile(busy), "0");
    // Other failures are final, and cancelling ends the wait.
    await rejects(() => agendaCommand(["7"]), "does not exist");
    await Deno.writeTextFile(busy, "1000000");
    const controller = new AbortController();
    const waiting = agendaCommand([], controller.signal);
    controller.abort(new Error("operator cancelled"));
    await rejects(() => waiting, "operator cancelled");
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(bin, { recursive: true });
  }
});

Deno.test("Agenda projection stops a stalled subprocess on deadline or cancellation and releases the issue lock", async () => {
  const repo = await Deno.realPath(await tempRepo());
  const previousPath = Deno.env.get("PATH");
  const bin = join(repo, "vault-bin");
  try {
    const agenda = join(bin, "agenda");
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    for (const cancel of [false, true]) {
      const pidFile = join(repo, `pid-${cancel}`);
      await Deno.writeTextFile(
        agenda,
        `#!/usr/bin/env python3
import os, pathlib, signal, sys, time
if sys.argv[1:] == ["--warmup"]:
    sys.exit(0)
signal.signal(signal.SIGTERM, signal.SIG_IGN)
pid_file = pathlib.Path(${JSON.stringify(pidFile)})
temp = pid_file.with_suffix(".tmp")
leader = os.getpid()
if os.fork():
    if ${cancel ? "True" : "False"}:
        os._exit(0)
    os.wait()
    os._exit(0)
temp.write_text(f"{leader} {os.getpid()}")
temp.rename(pid_file)
time.sleep(8)
pid_file.write_text("exited naturally")
`,
      );
      await Deno.chmod(agenda, 0o755);
      assert(
        (await new Deno.Command(agenda, { args: ["--warmup"] }).output())
          .success,
      );
      const fixture = fakeContext(repo, createState(issue));
      const logs: string[] = [];
      fixture.context.logger.info = (_message, values) =>
        logs.push(String(values.error));
      using watcher = Deno.watchFs(repo);
      const projected = withIssue(
        fixture.context,
        () => Promise.resolve("committed"),
      );
      if (cancel) {
        const cancelOnSpawn = async () => {
          for await (const event of watcher) {
            if (event.paths.includes(pidFile)) {
              fixture.controller.abort(new Error("operator cancelled"));
              return;
            }
          }
        };
        await Promise.race([cancelOnSpawn(), projected]);
      }
      equal(await projected, "committed");
      assert(
        logs.some((log) =>
          log.includes(cancel ? "operator cancelled" : "TimeoutError")
        ),
        logs.join("\n"),
      );
      for (const pid of (await Deno.readTextFile(pidFile)).split(" ")) {
        assert(/^\d+$/.test(pid), pid);
        // A killed orphan may be a zombie until the system reaps it.
        const ps = await new Deno.Command("ps", {
          args: ["-o", "stat=", "-p", pid],
          stdout: "piped",
        }).output();
        const status = new TextDecoder().decode(ps.stdout).trim();
        assert(
          !status || status.startsWith("Z"),
          `Agenda process ${pid} survived: ${status}`,
        );
      }
      await withIssue(fakeContext(repo).context, () => Promise.resolve());
    }
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("issue ownership rejects a second behavior before invoking its operation", async () => {
  const repo = await tempRepo();
  try {
    const { context } = fakeContext(repo);
    await withIssue(context, () => Promise.resolve("first"));
    let invoked = false;
    await rejects(
      () =>
        withIssue({ ...context, modelId: "different-behavior" }, () => {
          invoked = true;
          return Promise.resolve();
        }),
      "already belongs",
    );
    assert(!invoked);
  } finally {
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("vault workspace mismatch blocks lifecycle work before Agenda or state writes", async () => {
  const repo = await tempRepo();
  try {
    const fixture = fakeContext(repo, createState(issue));
    await Deno.writeTextFile(join(repo, "vault-workspace"), "other");
    await rejects(
      () =>
        behavior.methods.start.execute(
          { workerWorktree: repo },
          fixture.context,
        ),
      "does not match",
    );
    equal(fixture.writes, []);
  } finally {
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("lifecycle origin and implementation adoption canonicalize aliases and reject conflicts", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await stubAgenda(repo, false, bin);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const parent = join(repo, "worktrees");
    const alias = join(repo, "alias");
    await Deno.mkdir(parent);
    await Deno.symlink(parent, alias);
    const args = { worktree: join(alias, "issue-85"), branch: "issue-85" };
    const plan = {
      summary: "Repair behavior",
      steps: [{ id: "fix", description: "Repair and test", files: [] }],
      testingStrategy: "Focused tests",
      checks: [{
        id: "focused",
        command: ["cargo", "x", "test", "-p", "demo"],
        covers: ["fix"],
      }],
    };
    const approve = (state: LifecycleState) => {
      state = transition(state, "plan", plan);
      state = transition(state, "review_plan", {
        planVersion: state.planVersion,
        findings: [],
      });
      return transition(state, "approve", {
        planVersion: state.planVersion,
        request: "Implement this plan",
      });
    };
    const initial = transition(
      createState({ ...issue, digest: await digestIssue(issue) }),
      "triage",
      { classification: "bug", summary: "Confirmed reproduction" },
    );
    const fixture = fakeContext(repo, approve(initial));
    // The first invocation creates a previously nonexistent worktree through
    // a symlinked parent; subsequent invocations must accept the same input.
    await behavior.methods.implement.execute(args, fixture.context);
    const canonical = await Deno.realPath(args.worktree);
    equal(
      (await loadState(fixture.context)).implementation?.worktree,
      canonical,
    );
    await behavior.methods.implement.execute(args, fixture.context);
    fixture.resources.set("state", approve(await loadState(fixture.context)));
    await behavior.methods.implement.execute(args, fixture.context);
    const state = await loadState(fixture.context);
    equal(state.planVersion, 2);
    equal(state.phase, "implementing");
    equal(state.implementation?.worktree, canonical);
    for (
      const changed of [
        { ...args, worktree: repo },
        { ...args, branch: "different-branch" },
      ]
    ) {
      await rejects(
        () => behavior.methods.implement.execute(changed, fixture.context),
        "Implementation must remain in its existing worktree and branch",
      );
      equal(await loadState(fixture.context), state);
    }
    // A fresh lifecycle captures a canonical linked worktree root, even when
    // a direct caller supplies an alias/subdirectory. Repeated start is a no-op.
    const nested = join(args.worktree, "nested");
    await Deno.mkdir(nested);
    fixture.resources.set("state", null);
    const selection = {
      kind: "codex" as const,
      model: "custom",
      effort: "deep",
    };
    const write = fixture.context.writeResource;
    // Interrupt after durable state creation, before the claim is confirmed.
    fixture.context.writeResource = async (spec, name, value) => {
      const handle = await write(spec, name, value);
      if (spec === "state") throw new Error("Interrupted initial start");
      return handle;
    };
    await rejects(
      () =>
        behavior.methods.start.execute(
          { workerWorktree: nested, agent: selection },
          fixture.context,
        ),
      "Interrupted initial start",
    );
    equal((await loadState(fixture.context)).workerAgent, selection);
    fixture.context.writeResource = write;
    await behavior.methods.start.execute(
      { workerWorktree: nested, agent: { kind: "claude" } },
      fixture.context,
    );
    const started = await loadState(fixture.context);
    equal(started.workerWorktree, canonical);
    equal(started.workerAgent, selection);
    const writeCount = fixture.writes.length;
    await behavior.methods.start.execute(
      { workerWorktree: repo },
      fixture.context,
    );
    equal(await loadState(fixture.context), started);
    equal(fixture.writes.length, writeCount);
    // A fresh start refuses the main checkout and worktrees owned by another
    // issue before writing any state or claim.
    const owners = join(repo, ".git", "yinz-lifecycle", "worktree-owners.json");
    const other = join(repo, "worktrees", "other");
    await git(repo, "worktree", "add", "-b", "other", other);
    const registry = JSON.parse(await Deno.readTextFile(owners));
    registry.owners.push({
      issueKey: "default/99",
      worktree: await Deno.realPath(other),
    });
    await Deno.writeTextFile(owners, JSON.stringify(registry));
    const ownershipBefore = await Deno.readTextFile(owners);
    fixture.resources.set("state", null);
    for (
      const [workerWorktree, message] of [
        [repo, "not the main checkout"],
        [other, "already belongs to issue default/99"],
      ]
    ) {
      await rejects(
        () =>
          behavior.methods.start.execute({ workerWorktree }, fixture.context),
        message,
      );
      equal(fixture.writes.length, writeCount);
      equal(await Deno.readTextFile(owners), ownershipBefore);
    }
    const approved = approve(transition(started, "triage", {
      classification: "bug",
      summary: "Confirmed reproduction",
    }));
    fixture.resources.set("state", approved);
    await rejects(
      () =>
        behavior.methods.implement.execute({
          worktree: repo,
          branch: "conflict",
        }, fixture.context),
      "Implementation must adopt the recorded worker worktree",
    );
    const missing = join(repo, "must-not-create");
    await rejects(
      () =>
        behavior.methods.implement.execute({
          worktree: missing,
          branch: "conflict",
        }, fixture.context),
      "No such file",
    );
    equal(await loadState(fixture.context), approved);
    equal(await Deno.readTextFile(owners), ownershipBefore);
    const branch = await new Deno.Command("git", {
      cwd: repo,
      args: ["show-ref", "--verify", "--quiet", "refs/heads/conflict"],
    }).output();
    assert(!branch.success);
    await behavior.methods.implement.execute(args, fixture.context);
    equal(
      (await loadState(fixture.context)).implementation?.worktree,
      canonical,
    );
    equal((await loadState(fixture.context)).workerWorktree, canonical);
    await git(repo, "show-ref", "--verify", "refs/heads/issue-85");
    // Another issue's start claim that never saved state is reclaimed, and
    // the new start confirms its own claim once its state is saved.
    const abandoned = join(repo, "worktrees", "abandoned");
    await git(repo, "worktree", "add", "-b", "abandoned", abandoned);
    const abandonedPath = await Deno.realPath(abandoned);
    const ownedBy = async (worktree: string) =>
      JSON.parse(await Deno.readTextFile(owners)).owners.filter((
        owner: { worktree: string },
      ) => owner.worktree === worktree);
    const seeded = JSON.parse(await Deno.readTextFile(owners));
    seeded.owners.push({
      issueKey: "default/99",
      worktree: abandonedPath,
      pending: true,
    });
    await Deno.writeTextFile(owners, JSON.stringify(seeded));
    fixture.resources.set("state", null);
    await behavior.methods.start.execute(
      { workerWorktree: abandoned },
      fixture.context,
    );
    const restarted = await loadState(fixture.context);
    equal(restarted.workerWorktree, abandonedPath);
    const confirmed = [{ issueKey: "default/85", worktree: abandonedPath }];
    equal(await ownedBy(abandonedPath), confirmed);
    // Repeated start confirms a claim left pending after its state was saved.
    const pending = JSON.parse(await Deno.readTextFile(owners));
    pending.owners = pending.owners.map((owner: { worktree: string }) =>
      owner.worktree === abandonedPath ? { ...owner, pending: true } : owner
    );
    await Deno.writeTextFile(owners, JSON.stringify(pending));
    const restartWrites = fixture.writes.length;
    await behavior.methods.start.execute(
      { workerWorktree: abandoned },
      fixture.context,
    );
    equal(fixture.writes.length, restartWrites);
    equal(await ownedBy(abandonedPath), confirmed);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

async function stubAgenda(
  repo: string,
  completed = false,
  bin = join(repo, "agenda-bin"),
): Promise<string> {
  await Deno.mkdir(bin, { recursive: true });
  const envelope = {
    schema_version: 1,
    item: {
      id: issue.itemId,
      kind: "task",
      text: issue.text,
      note: issue.note,
      status: completed ? "done" : "pending",
      completed,
      blocked: false,
      discarded_at: null,
      assignments: [],
    },
  };
  const store = join(bin, "item.json");
  await Deno.writeTextFile(store, JSON.stringify(envelope));
  await Deno.writeTextFile(
    join(bin, "agenda"),
    `#!/usr/bin/env python3
import json, pathlib, sys
store = pathlib.Path(${JSON.stringify(store)})
record = json.loads(store.read_text())
args = sys.argv[1:]
assert args[:4] == ["--workspace", "default", "--json", "item"]
if args[4:] == ["show", "85"]:
    print(json.dumps(record))
else:
    assert args[4] == "status" and args[5] in ("in-progress", "waiting") and args[6:] == ["85"]
    assert record["item"]["status"] != args[5], "redundant status write"
    fail = store.with_name("fail-status-once")
    if fail.exists():
        fail.unlink()
        sys.exit(1)
    record["item"]["status"] = args[5]
    store.write_text(json.dumps(record))
    print(json.dumps({"items": [record["item"]]}))
`,
  );
  await Deno.chmod(join(bin, "agenda"), 0o755);
  return bin;
}

async function exists(path: string): Promise<boolean> {
  try {
    await Deno.lstat(path);
    return true;
  } catch (error) {
    if (error instanceof Deno.errors.NotFound) return false;
    throw error;
  }
}

Deno.test("repeated start recognizes a merged legacy outcome rollback by recovery ID and target phase", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const rollbackId = crypto.randomUUID();
    const merged = { ...createState(issue), phase: "merged", rollbackId };
    const fixture = fakeContext(repo, merged);
    for (
      const [id, phase, status] of [
        [rollbackId, "merged", "waiting"],
        [crypto.randomUUID(), "merged", "in-progress"],
        [rollbackId, "merged", "waiting"],
        [rollbackId, "ready", "in-progress"],
      ]
    ) {
      fixture.resources.set("recovery", { id, next: { ...merged, phase } });
      await behavior.methods.start.execute({}, fixture.context);
      equal(
        JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status,
        status,
      );
    }
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("start with newWorktree records the created canonical worktree; repeated start resumes", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo);
    const logged: string[] = [];
    fixture.context.logger = {
      info: (message: string) => logged.push(message),
    } as Context["logger"];
    await behavior.methods.start.execute(
      { newWorktree: true, agent: { kind: "claude" } },
      fixture.context,
    );
    const canonical = join(await Deno.realPath(repo), ".worktrees", "issue-85");
    const started = await loadState(fixture.context);
    equal(started.workerWorktree, canonical);
    equal(started.workerAgent, { kind: "claude" });
    equal(started.phase, "planning");
    assert(logged.includes("Created {worktree} on {branch} from local main"));
    await git(canonical, "symbolic-ref", "--quiet", "HEAD");
    const branch = await new Deno.Command("git", {
      cwd: canonical,
      args: ["symbolic-ref", "--quiet", "--short", "HEAD"],
    }).output();
    equal(new TextDecoder().decode(branch.stdout).trim(), "issue-85");
    const owners = join(repo, ".git", "yinz-lifecycle", "worktree-owners.json");
    const confirmed = [{ issueKey: "default/85", worktree: canonical }];
    equal(JSON.parse(await Deno.readTextFile(owners)).owners, confirmed);
    // Repeated start never replaces the origin, whatever the caller supplies.
    const writes = fixture.writes.length;
    for (const args of [{ newWorktree: true }, { workerWorktree: repo }, {}]) {
      await behavior.methods.start.execute(args, fixture.context);
      equal(await loadState(fixture.context), started);
      equal(fixture.writes.length, writes);
    }
    // Repeated start leaves a failed assignment for the operator to resolve.
    fixture.resources.set("agent-task", {
      status: "running",
      lastError: "Launch rejected",
    });
    await behavior.methods.start.execute({}, fixture.context);
    equal(
      JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status,
      "waiting",
    );
    fixture.resources.delete("agent-task");
    // A start that lost its state adopts the existing worktree without creating it.
    fixture.resources.set("state", null);
    logged.length = 0;
    await behavior.methods.start.execute(
      { newWorktree: true },
      fixture.context,
    );
    equal((await loadState(fixture.context)).workerWorktree, canonical);
    assert(!logged.includes("Created {worktree} on {branch} from local main"));
    equal(JSON.parse(await Deno.readTextFile(owners)).owners, confirmed);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("direct worker leaves the Agenda item pending without a matching lifecycle", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo);
    await rejects(
      () => behavior.methods.start.execute({}, fixture.context),
      "Supply exactly one",
    );
    const run = () =>
      behavior.methods.run_agent.execute({
        role: "triage",
        session: "development",
        control: { session: "development", paneId: "terminal_1" },
        kind: "claude",
        startupTimeoutSeconds: 120,
        timeoutSeconds: 600,
      }, {
        ...fixture.context,
        runModel() {
          throw new Error("unexpected worker launch");
        },
        dataRepository: { getContent: () => Promise.resolve(null) },
      });
    const status = async () =>
      JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status;
    await rejects(run, "expected object");
    equal(await status(), "pending");
    fixture.resources.set("state", createState({ ...issue, itemId: 86 }));
    await rejects(run, "does not match");
    equal(await status(), "pending");
    assert(!fixture.resources.has("agent-task"));
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("cancelled direct workers restore waiting and release the lock when cleanup stalls", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const status = async () =>
      JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status;
    const fixture = fakeContext(
      repo,
      createState({ ...issue, digest: await digestIssue(issue) }),
    );
    const methods = createAgentMethods({
      ...defaultDependencies,
      submissionPreflight: () => Promise.resolve(),
      publishAssignment: () => Promise.resolve(),
    });
    const logs: string[] = [];
    for (const attempt of ["run", "recover", "stalled cleanup"]) {
      const controller = new AbortController();
      const context: IssueAgentContext = {
        ...fixture.context,
        signal: controller.signal,
        logger: { info: (_message, values) => logs.push(String(values.error)) },
        dataRepository: { getContent: () => Promise.resolve(null) },
        runModel: async ({ method }) => {
          if (method === "open") return { ok: true };
          equal(method, attempt === "run" ? "run" : "recover");
          equal(await status(), "in-progress");
          if (attempt === "stalled cleanup") {
            await Deno.writeTextFile(
              join(bin, "agenda"),
              "#!/bin/sh\nexec sleep 10\n",
            );
          }
          controller.abort(new Error("worker interrupted"));
          throw controller.signal.reason;
        },
      };
      await rejects(() =>
        attempt === "run"
          ? methods.run_agent.execute({
            role: "triage",
            session: "development",
            control: { session: "development", paneId: "terminal_1" },
            kind: "claude",
            startupTimeoutSeconds: 120,
            timeoutSeconds: 600,
          }, context)
          : methods.resume_agent.execute({}, context), "worker interrupted");
      if (attempt === "stalled cleanup") {
        assert(
          logs.some((log) => log.includes("TimeoutError")),
          logs.join("\n"),
        );
        const next = {
          ...fakeContext(repo).context,
          signal: AbortSignal.timeout(5000),
        };
        await withIssue(next, () => Promise.resolve());
      } else {
        equal(await status(), "waiting");
      }
    }
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("direct worker preparation marks a newly blocked claimed issue waiting", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo);
    await behavior.methods.start.execute(
      { newWorktree: true },
      fixture.context,
    );
    const store = join(bin, "item.json");
    const record = JSON.parse(await Deno.readTextFile(store));
    equal(record.item.status, "in-progress");
    record.item.blocked = true;
    await Deno.writeTextFile(store, JSON.stringify(record));
    await rejects(() =>
      behavior.methods.run_agent.execute({
        role: "triage",
        session: "development",
        control: { session: "development", paneId: "terminal_1" },
        kind: "claude",
        startupTimeoutSeconds: 120,
        timeoutSeconds: 600,
      }, {
        ...fixture.context,
        runModel() {
          throw new Error("unexpected worker launch");
        },
        dataRepository: { getContent: () => Promise.resolve(null) },
      }), "blocked by unfinished prerequisites");
    equal(JSON.parse(await Deno.readTextFile(store)).item.status, "waiting");
    assert(!fixture.resources.has("agent-task"));
    await behavior.methods.start.execute({}, fixture.context);
    equal(JSON.parse(await Deno.readTextFile(store)).item.status, "waiting");
    const unblocked = JSON.parse(await Deno.readTextFile(store));
    unblocked.item.blocked = false;
    await Deno.writeTextFile(store, JSON.stringify(unblocked));
    await behavior.methods.start.execute({}, fixture.context);
    equal(
      JSON.parse(await Deno.readTextFile(store)).item.status,
      "in-progress",
    );
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("start accepts a plugin kind from the control session and refuses others without a trace", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    const calls = join(bin, "yinz-calls");
    await Deno.writeTextFile(
      join(bin, "yinz"),
      `#!/usr/bin/env python3
import json, pathlib, sys
with pathlib.Path(${JSON.stringify(calls)}).open("a") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
assert sys.argv[1:] == ["--session", "dev", "agent", "launch-support", "--json"], sys.argv
print(json.dumps({"outcome": "ok", "prompt_kinds": ["claude", "echo-agent"]}))
`,
      { mode: 0o755 },
    );
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const owners = join(repo, ".git", "yinz-lifecycle", "worktree-owners.json");
    const control = { session: "dev", paneId: "terminal_0" };
    const fixture = fakeContext(repo);
    for (
      const [args, message] of [
        [
          { agent: { kind: "reports-only" }, control },
          "not registered with prompt support in session dev",
        ],
        [
          { agent: { kind: "echo-agent" }, control: {} },
          "a running Yinz session must confirm it",
        ],
      ] as const
    ) {
      await rejects(
        () =>
          behavior.methods.start.execute(
            { newWorktree: true, ...args },
            fixture.context,
          ),
        message,
      );
      equal(fixture.writes, []);
      assert(!await exists(owners));
      assert(!await exists(join(repo, ".worktrees")));
    }
    const agent = { kind: "echo-agent", model: "echo-large", effort: "deep" };
    await behavior.methods.start.execute(
      { newWorktree: true, agent, control },
      fixture.context,
    );
    equal((await loadState(fixture.context)).workerAgent, agent);
    // A repeated start returns the issue without asking the session again.
    const asked = await Deno.readTextFile(calls);
    await behavior.methods.start.execute(
      { newWorktree: true, agent: { kind: "reports-only" }, control: {} },
      fixture.context,
    );
    equal((await loadState(fixture.context)).workerAgent, agent);
    equal(await Deno.readTextFile(calls), asked);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("start rejects both or neither of workerWorktree/newWorktree before any claim or state write", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const worktree = join(repo, "feature");
    await git(repo, "worktree", "add", "-b", "feature", worktree);
    const owners = join(repo, ".git", "yinz-lifecycle", "worktree-owners.json");
    Deno.env.set("PATH", `${await stubAgenda(repo)}:${previousPath ?? ""}`);
    const fixture = fakeContext(repo);
    for (
      const args of [
        {},
        { workerWorktree: "  " },
        { workerWorktree: worktree, newWorktree: true },
      ]
    ) {
      await rejects(
        () => behavior.methods.start.execute(args, fixture.context),
        "Supply exactly one of workerWorktree or newWorktree",
      );
      equal(fixture.writes, []);
      assert(!await exists(owners));
      assert(!await exists(join(repo, ".worktrees")));
    }
    // A non-pending Agenda item never creates a worktree.
    Deno.env.set(
      "PATH",
      `${await stubAgenda(repo, true)}:${previousPath ?? ""}`,
    );
    await rejects(
      () =>
        behavior.methods.start.execute({ newWorktree: true }, fixture.context),
      "Agenda issue is already completed",
    );
    equal(fixture.writes, []);
    assert(!await exists(owners));
    assert(!await exists(join(repo, ".worktrees")));
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("implement with no arguments adopts the recorded worker worktree and its branch", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await stubAgenda(repo, false, bin);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const worktree = join(repo, "worktrees", "issue-85");
    await git(repo, "worktree", "add", "-b", "issue-85", worktree);
    const canonical = await Deno.realPath(worktree);
    const approve = (state: LifecycleState) => {
      state = transition(state, "triage", {
        classification: "bug",
        summary: "Confirmed reproduction",
      });
      state = transition(state, "plan", {
        summary: "Repair behavior",
        steps: [{ id: "fix", description: "Repair and test", files: [] }],
        testingStrategy: "Focused tests",
        checks: [{
          id: "focused",
          command: ["cargo", "x", "test", "-p", "demo"],
          covers: ["fix"],
        }],
      });
      state = transition(state, "review_plan", {
        planVersion: state.planVersion,
        findings: [],
      });
      return transition(state, "approve", {
        planVersion: state.planVersion,
        request: "Implement this plan",
      });
    };
    const digested = { ...issue, digest: await digestIssue(issue) };
    // A legacy lifecycle without a recorded worktree must name both.
    const legacy = approve(createState(digested));
    const fixture = fakeContext(repo, legacy);
    for (const args of [{}, { worktree }, { branch: "issue-85" }]) {
      await rejects(
        () => behavior.methods.implement.execute(args, fixture.context),
        "supply both worktree and branch",
      );
      equal(await loadState(fixture.context), legacy);
    }
    // A detached or main worker worktree is rejected before Git preparation.
    const approved = approve(createState(digested, worktree));
    fixture.resources.set("state", approved);
    await git(worktree, "checkout", "--quiet", "--detach");
    await rejects(
      () => behavior.methods.implement.execute({}, fixture.context),
      "at a detached HEAD",
    );
    equal(await loadState(fixture.context), approved);
    await git(worktree, "checkout", "--quiet", "issue-85");
    await behavior.methods.implement.execute({}, fixture.context);
    const adopted = await loadState(fixture.context);
    equal(adopted.phase, "implementing");
    equal(adopted.implementation, { worktree: canonical, branch: "issue-85" });
    const owners = JSON.parse(
      await Deno.readTextFile(
        join(repo, ".git", "yinz-lifecycle", "worktree-owners.json"),
      ),
    ).owners;
    equal(owners, [{
      branch: "issue-85",
      issueKey: "default/85",
      worktree: canonical,
    }]);
    // Repeating it keeps the recorded branch without inspecting the checkout.
    await behavior.methods.implement.execute({}, fixture.context);
    equal(await loadState(fixture.context), adopted);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

async function reviewedMarker(repo: string) {
  let state = transition(
    createState({ ...issue, digest: await digestIssue(issue) }),
    "triage",
    { classification: "bug", summary: "Confirmed reproduction" },
  );
  state = transition(state, "plan", {
    summary: "Add a marker",
    steps: [{ id: "marker", description: "Add marker", files: ["m.txt"] }],
    testingStrategy: "Inspect the marker",
    checks: [
      {
        id: "contents",
        command: ["grep", "-c", "marker", "m.txt"],
        covers: ["marker"],
      },
      {
        id: "quoting",
        command: ["sh", "-c", 'printf "%s\\n" "$0"; exit 3', "a b; c"],
        covers: ["marker"],
      },
    ],
  });
  state = transition(state, "review_plan", { planVersion: 1, findings: [] });
  state = transition(state, "approve", { planVersion: 1, request: "Go" });
  const fixture = fakeContext(repo, state);
  const worktree = join(repo, "worktrees", "issue-85");
  await behavior.methods.implement.execute(
    { worktree, branch: "issue-85" },
    fixture.context,
  );
  await Deno.writeTextFile(join(worktree, "m.txt"), "marker\n");
  await git(worktree, "add", "m.txt");
  await git(
    worktree,
    "-c",
    "user.name=Lifecycle Test",
    "-c",
    "user.email=test@example.invalid",
    "-c",
    "commit.gpgsign=false",
    "commit",
    "-m",
    "Add marker",
  );
  const head = new TextDecoder().decode(
    (await new Deno.Command("git", {
      cwd: worktree,
      args: ["rev-parse", "HEAD"],
      stdout: "piped",
    }).output()).stdout,
  ).trim();
  fixture.resources.set(
    "state",
    transition(await loadState(fixture.context), "review_code", {
      planVersion: 1,
      commit: head,
      steps: [{ id: "marker", status: "implemented" }],
      findings: [],
    }),
  );
  fixture.resources.set("state", withUx(await loadState(fixture.context)));
  return { fixture, worktree, head };
}

Deno.test("verify runs approved checks at the reviewed commit and refuses a moved or dirty worktree", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await stubAgenda(repo, false, bin);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const { fixture, worktree, head } = await reviewedMarker(repo);
    await rejects(() =>
      behavior.methods.review_code.execute({
        planVersion: 1,
        commit: head,
        findings: [],
        steps: [{ id: "marker", status: "implemented" }],
        scope: {
          kind: "delta",
          base: "b".repeat(40),
          paths: ["m.txt"],
          findings: [],
        },
      }, fixture.context), "matching repair baseline");
    await behavior.methods.verify.execute({}, fixture.context);
    const verification = (await loadState(fixture.context)).verification!;
    equal(verification.commit, head);
    equal(verification.status, "failed");
    equal(
      verification.checks.map((check) => [check.exitCode, check.status]),
      [[0, "passed"], [3, "failed"]],
    );
    const contents = fixture.files.get(verification.checks[0].log!)!;
    equal(contents.spec, "check-log");
    assert(
      contents.text.includes("$ grep -c marker m.txt\n1\n"),
      contents.text,
    );
    // argv reaches the command verbatim, without shell splitting.
    const quoting = fixture.files.get(verification.checks[1].log!)!.text;
    assert(quoting.includes("\na b; c\nexit 3 after"), quoting);
    equal(verification.baseline, undefined);
    equal(verification.rebaseProbe, undefined);
    // An explicit rerun replaces the failed record at the same commit. The
    // control checkout's settings are read live, so it adds a baseline check
    // and the real rebase probe.
    await Deno.writeTextFile(
      join(repo, ".yinz", "issue-lifecycle.json"),
      JSON.stringify({
        verification: {
          baselineChecks: [{
            id: "marker",
            command: ["grep", "-q", "marker", "m.txt"],
          }],
        },
      }),
    );
    fixture.resources.set("state", withUx(await loadState(fixture.context)));
    await behavior.methods.verify.execute({}, fixture.context);
    const rerun = (await loadState(fixture.context)).verification!;
    assert(rerun.id !== verification.id);
    const main = new TextDecoder().decode(
      (await new Deno.Command("git", {
        cwd: repo,
        args: ["rev-parse", "refs/heads/main"],
        stdout: "piped",
      }).output()).stdout,
    ).trim();
    equal(rerun.rebaseProbe, { main, status: "clean" });
    equal(
      rerun.baseline?.map((check) => [check.id, check.status, check.log]),
      [["marker", "passed", `baseline-log-${rerun.id}-marker`]],
    );
    equal(fixture.files.get(rerun.baseline![0].log!)?.spec, "check-log");
    equal(rerun.status, "failed");
    const before = await loadState(fixture.context);
    await Deno.writeTextFile(join(worktree, "untracked.txt"), "dirty\n");
    await rejects(
      () => behavior.methods.verify.execute({}, fixture.context),
      "clean implementation worktree's current commit",
    );
    await Deno.remove(join(worktree, "untracked.txt"));
    await git(
      worktree,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "--allow-empty",
      "-m",
      "Unreviewed change",
    );
    await rejects(
      () => behavior.methods.verify.execute({}, fixture.context),
      "clean implementation worktree's current commit",
    );
    equal(await loadState(fixture.context), before);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("cancelled direct verification retries reconcile the saved evidence", async () => {
  const repo = await Deno.realPath(await tempRepo());
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = await stubAgenda(repo);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const status = async () =>
      JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status;
    const { fixture } = await reviewedMarker(repo);
    await behavior.methods.verify.execute({}, fixture.context);
    const failed = await loadState(fixture.context);
    equal(failed.verification?.status, "failed");
    equal(await status(), "waiting");

    const helper = join(repo, "scripts", "issue_lifecycle", "git_ops.py");
    const original = join(repo, "original-git-helper.py");
    await Deno.rename(helper, original);
    const started = join(repo, "verifying");
    for (const stage of ["rebase-probe", "check", "after-save"]) {
      const retry = fakeContext(repo, failed);
      await Deno.writeTextFile(
        helper,
        `import io, json, pathlib, runpy, signal, sys, time
raw = sys.stdin.read()
action = json.loads(raw)["action"]
if action == "verification-settings":
    print(json.dumps({"rebaseProbe": True, "baselineChecks": []}))
elif action == ${JSON.stringify(stage)}:
    def interrupted(*args):
        print(json.dumps({"error": "verification interrupted"}))
        sys.exit(1)
    signal.signal(signal.SIGTERM, interrupted)
    pathlib.Path(${JSON.stringify(started)}).touch()
    time.sleep(10)
    sys.exit("fixture did not cancel verification")
elif action == "check":
    print(json.dumps({"exitCode": 0, "durationMs": 1, "worktreeUnchanged": True}))
else:
    sys.stdin = io.StringIO(raw)
    runpy.run_path(${JSON.stringify(original)}, run_name="__main__")
`,
      );
      if (stage === "after-save") {
        const write = retry.context.writeResource;
        retry.context.writeResource = async (spec, name, value) => {
          const handle = await write(spec, name, value);
          if (name === "state") {
            retry.controller.abort(new Error("verification interrupted"));
            throw retry.controller.signal.reason;
          }
          return handle;
        };
        await rejects(
          () => behavior.methods.verify.execute({}, retry.context),
          "verification interrupted",
        );
        equal((await loadState(retry.context)).verification?.status, "passed");
        equal(await status(), "in-progress");
      } else {
        using watcher = Deno.watchFs(repo);
        const verify = rejects(
          () => behavior.methods.verify.execute({}, retry.context),
          "verification interrupted",
        );
        const cancel = async () => {
          for await (const event of watcher) {
            if (event.paths.includes(started)) {
              equal(await status(), "in-progress");
              retry.controller.abort(new Error("verification interrupted"));
              return;
            }
          }
        };
        await Promise.race([cancel(), verify]);
        await verify;
        await Deno.remove(started);
        equal(await loadState(retry.context), failed);
        equal(await status(), "waiting");
      }
    }
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("decision methods bind to the current handoff and derive recorded values", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await stubAgenda(repo, false, bin);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    let state = transition(
      createState({ ...issue, digest: await digestIssue(issue) }),
      "triage",
      { classification: "bug", summary: "Confirmed reproduction" },
    );
    state = transition(state, "plan", {
      summary: "Add a marker",
      steps: [{ id: "marker", description: "Add marker", files: ["m.txt"] }],
      testingStrategy: "Inspect the marker",
      checks: [{
        id: "contents",
        command: ["grep", "-c", "marker", "m.txt"],
        covers: ["marker"],
      }],
    });
    state = transition(state, "review_plan", { planVersion: 1, findings: [] });
    const fixture = fakeContext(repo, state);
    // Publish a handoff exactly as drive records it for the current state.
    const publish = async (
      decision: "approve_plan" | "authorize_merge",
      id: string,
    ) => {
      const current = await loadState(fixture.context);
      fixture.resources.set(
        "handoff",
        HandoffSchema.parse({
          id,
          status: "current",
          decision,
          reason: "Fixture",
          createdAt: "2026-11-14T12:00:00.000Z",
          state: current,
          ...(current.codeReview && current.uxReview
            ? { codeReviewFingerprint: codeReviewFingerprint(current) }
            : {}),
          reviewFingerprint: reviewFingerprint(current),
          planVersion: current.plan!.version,
          ...(current.codeReview ? { commit: current.codeReview.commit } : {}),
          presentation: "Fixture",
        }),
      );
    };
    const approval = "a6da10b0-c980-4b82-b920-640238095f1a";
    await publish("approve_plan", approval);
    const pending = {
      request: "Repair blocking findings",
      createdAt: "2026-11-14T12:00:00.000Z",
      issueDigest: state.issue.digest,
      planVersion: 0,
      rounds: 0,
    };
    fixture.resources.set("driver", { autoRepair: pending });
    // Lose the optional post-approval read after the original handoff was consumed.
    for (const name of ["state", "handoff"]) {
      for (const malformed of [false, true]) {
        const interrupted = fakeContext(repo, state);
        interrupted.resources.set("handoff", fixture.resources.get("handoff"));
        const read = interrupted.context.readResource;
        interrupted.context.readResource = (key) => {
          if (
            key === name &&
            (interrupted.resources.get("state") as LifecycleState).phase ===
              "approved"
          ) {
            return malformed
              ? Promise.resolve({})
              : Promise.reject(new Error("lost read"));
          }
          return read(key);
        };
        const logs: string[] = [];
        interrupted.context.logger.info = (message) => logs.push(message);
        const saved = await behavior.methods.approve.execute(
          { handoffId: approval, request: "Approve plan version 1" },
          interrupted.context,
        );
        assert(saved.dataHandles.some((handle) => handle.name === "state"));
        equal(
          HandoffSchema.parse(interrupted.resources.get("handoff")).status,
          "invalidated",
        );
        assert(
          logs.some((log) => log.includes("next lifecycle action will retry")),
        );
      }
    }
    const status = async () =>
      JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status;
    await behavior.methods.start.execute({}, fixture.context);
    equal(await status(), "waiting");
    await Deno.writeTextFile(join(bin, "fail-status-once"), "");
    const before = await loadState(fixture.context);
    await rejects(
      () =>
        behavior.methods.approve.execute({
          handoffId: "b6da10b0-c980-4b82-b920-640238095f1a",
          request: "Approve plan version 1",
        }, fixture.context),
      "stale",
    );
    equal(await loadState(fixture.context), before);
    equal(fixture.resources.get("driver"), { autoRepair: pending });
    const saved = await behavior.methods.approve.execute(
      { handoffId: approval, request: "Approve plan version 1" },
      fixture.context,
    );
    equal(fixture.resources.get("driver"), {
      autoRepair: { ...pending, planVersion: 1 },
    });
    assert(saved.dataHandles.some((handle) => handle.name === "driver"));
    equal((await loadState(fixture.context)).approval, {
      planVersion: 1,
      request: "Approve plan version 1",
    });
    // Approval is durable even when Agenda is unavailable. Resume reconciles
    // the saved state without submitting or recording another approval.
    equal(await status(), "waiting");
    const writes = fixture.writes.length;
    await behavior.methods.start.execute({}, fixture.context);
    equal(await status(), "in-progress");
    equal(fixture.writes.length, writes);
    const worktree = join(repo, "worktrees", "issue-85");
    await behavior.methods.implement.execute(
      { worktree, branch: "issue-85" },
      fixture.context,
    );
    await Deno.writeTextFile(join(worktree, "m.txt"), "marker\n");
    await git(worktree, "add", "m.txt");
    await git(
      worktree,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "-m",
      "Add marker",
    );
    const head = new TextDecoder().decode(
      (await new Deno.Command("git", {
        cwd: worktree,
        args: ["rev-parse", "HEAD"],
        stdout: "piped",
      }).output()).stdout,
    ).trim();
    fixture.resources.set(
      "state",
      transition(await loadState(fixture.context), "review_code", {
        planVersion: 1,
        commit: head,
        steps: [{ id: "marker", status: "implemented" }],
        findings: [],
      }),
    );
    fixture.resources.set("state", withUx(await loadState(fixture.context)));
    await behavior.methods.verify.execute({}, fixture.context);
    equal((await loadState(fixture.context)).verification?.status, "passed");
    // The approval handoff no longer matches the state, so it cannot authorize merge.
    await rejects(
      () =>
        behavior.methods.ready.execute(
          { handoffId: approval, mergeRequest: "Merge it" },
          fixture.context,
        ),
      "stale",
    );
    const merge = "c6da10b0-c980-4b82-b920-640238095f1a";
    await publish("authorize_merge", merge);
    await behavior.methods.ready.execute(
      { handoffId: merge, mergeRequest: "Merge it" },
      fixture.context,
    );
    const ready = await loadState(fixture.context);
    equal(ready.phase, "ready");
    equal(ready.mergeAuthorization, {
      commit: head,
      planVersion: 1,
      request: "Merge it",
    });
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("plan finding deferral records through the behavior but never overrides operational prerequisites", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    Deno.env.set("PATH", `${await stubAgenda(repo)}:${previousPath ?? ""}`);
    let state = transition(
      createState({ ...issue, digest: await digestIssue(issue) }),
      "triage",
      { classification: "bug", summary: "Confirmed reproduction" },
    );
    state = transition(state, "plan", {
      summary: "Add a marker",
      steps: [{ id: "marker", description: "Add marker", files: ["m.txt"] }],
      testingStrategy: "Inspect the marker",
      checks: [{
        id: "contents",
        command: ["grep", "-c", "marker", "m.txt"],
        covers: ["marker"],
      }],
    });
    state = transition(state, "review_plan", {
      planVersion: 1,
      findings: [{
        id: "gap",
        severity: "high",
        description: "Caller bypasses validation",
        requirement: "Validate every caller",
        mechanism: "The legacy caller skips the new check",
        evidence: ["m.txt:1"],
      }],
    });
    const fixture = fakeContext(repo, state);
    const handoffId = "e6da10b0-c980-4b82-b920-640238095f1a";
    fixture.resources.set(
      "handoff",
      HandoffSchema.parse({
        id: handoffId,
        status: "current",
        decision: "authorize_plan_revision",
        reason: "Fixture",
        createdAt: "2026-11-20T12:00:00.000Z",
        state,
        reviewFingerprint: reviewFingerprint(state),
        planVersion: 1,
        proposedPlanVersion: 2,
        presentation: "Fixture",
      }),
    );
    const decision = {
      handoffId,
      request: "Plan v1 is sufficient; defer gap to code review",
      ignore: ["gap"],
    };
    // An incomplete rollback is an operational prerequisite, not a finding:
    // even the user's explicit deferral cannot skip it.
    fixture.resources.set("recovery", {
      id: "f6da10b0-c980-4b82-b920-640238095f1a",
      step: "plan",
      request: "Replan",
      createdAt: "2026-11-20T12:00:00.000Z",
      status: "pending",
      before: state,
      next: state,
    });
    await rejects(
      () => behavior.methods.approve.execute(decision, fixture.context),
      "Rollback is incomplete",
    );
    equal(await loadState(fixture.context), state);
    fixture.resources.delete("recovery");
    // Without the deferral, the default gate still blocks.
    await rejects(
      () =>
        behavior.methods.approve.execute(
          { handoffId, request: decision.request },
          fixture.context,
        ),
      "unresolved blocking findings",
    );
    await behavior.methods.approve.execute(decision, fixture.context);
    const approved = await loadState(fixture.context);
    equal(approved.phase, "approved");
    equal(approved.planReview, state.planReview);
    equal(approved.approval, {
      planVersion: 1,
      request: decision.request,
      deferredFindings: {
        handoffId,
        reviewFingerprint: reviewFingerprint(state),
        findings: state.planReview!.findings,
      },
    });
    // The immutable event records the decision for audit.
    const event = EventSchema.parse(
      fixture.writes.findLast((w) => w.spec === "event")!.value,
    );
    equal(event.action, "approve");
    equal(event.state.approval, approved.approval);
    // The answered handoff is spent: replaying the decision is stale.
    await rejects(
      () => behavior.methods.approve.execute(decision, fixture.context),
      "stale",
    );
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("a failed merge gate is recorded with its log, survives repair and appears in the next receipt", () =>
  exerciseMergeGate(false));
Deno.test("cancelling a running merge gate returns the Agenda issue to waiting", () =>
  exerciseMergeGate(true));

async function exerciseMergeGate(cancelDuringCi: boolean) {
  const repo = await Deno.realPath(await tempRepo());
  const saved = Object.fromEntries(
    ["PATH", "CARGO_HOME", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"].map(
      (name) => [name, Deno.env.get(name)],
    ),
  );
  const commit = (cwd: string, message: string) =>
    git(
      cwd,
      "-c",
      "user.name=Lifecycle Test",
      "-c",
      "user.email=test@example.invalid",
      "-c",
      "commit.gpgsign=false",
      "commit",
      "--allow-empty",
      "-m",
      message,
    );
  const revParse = async (cwd: string) =>
    new TextDecoder().decode(
      (await new Deno.Command("git", {
        cwd,
        args: ["rev-parse", "HEAD"],
        stdout: "piped",
      }).output()).stdout,
    ).trim();
  try {
    // Merging needs a clean main checkout; keep test fixtures out of it.
    await Deno.writeTextFile(
      join(repo, ".gitignore"),
      "bin/\nworktrees/\ncargo-home/\n__pycache__/\n",
    );
    await git(repo, "add", ".gitignore");
    await commit(repo, "Ignore fixtures");
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await Deno.mkdir(join(repo, "cargo-home"));
    await stubAgenda(repo, false, bin);
    // The first gate fails one test; later gates pass.
    const counter = join(repo, "cargo-home", "calls");
    await Deno.writeTextFile(
      join(bin, "cargo"),
      `#!/usr/bin/env python3
import pathlib, sys
assert sys.argv[1:] == ["x", "ci", "check"]
counter = pathlib.Path(${JSON.stringify(counter)})
calls = int(counter.read_text()) if counter.exists() else 0
counter.write_text(str(calls + 1))
if ${cancelDuringCi ? "True" : "False"}:
    import time
    time.sleep(15)
print(">> ci phase lint: passed")
if calls == 0:
    print("        FAIL [   0.019s] (1/4) demo tests::flaky")
    print(">> ci phase test: failed")
    print("\\n>> Failed: test")
    sys.exit(101)
print(">> ci phase test: passed")
print("\\n>> All checks passed")
`,
    );
    await Deno.chmod(join(bin, "cargo"), 0o755);
    Deno.env.set("PATH", `${bin}:${saved.PATH ?? ""}`);
    Deno.env.set("CARGO_HOME", join(repo, "cargo-home"));
    Deno.env.delete("CARGO_TARGET_DIR");
    Deno.env.delete("CARGO_BUILD_TARGET_DIR");
    let state = transition(
      createState({ ...issue, digest: await digestIssue(issue) }),
      "triage",
      { classification: "bug", summary: "Confirmed reproduction" },
    );
    state = transition(state, "plan", {
      summary: "Add a marker",
      steps: [{ id: "marker", description: "Add marker", files: ["m.txt"] }],
      testingStrategy: "Inspect the marker",
      checks: [{ id: "true", command: ["true"], covers: ["marker"] }],
    });
    state = transition(state, "review_plan", { planVersion: 1, findings: [] });
    state = transition(state, "approve", { planVersion: 1, request: "Go" });
    const fixture = fakeContext(repo, state);
    const worktree = join(repo, "worktrees", "issue-85");
    await behavior.methods.implement.execute(
      { worktree, branch: "issue-85" },
      fixture.context,
    );
    // Review, verify and authorize the worktree's current commit.
    const authorize = async () => {
      const head = await revParse(worktree);
      fixture.resources.set(
        "state",
        transition(await loadState(fixture.context), "review_code", {
          planVersion: 1,
          commit: head,
          steps: [{ id: "marker", status: "implemented" }],
          findings: [],
        }),
      );
      fixture.resources.set("state", withUx(await loadState(fixture.context)));
      await behavior.methods.verify.execute({}, fixture.context);
      fixture.resources.set(
        "state",
        transition(await loadState(fixture.context), "ready", {
          commit: head,
          mergeRequest: "Merge it",
        }),
      );
    };
    await commit(worktree, "First attempt");
    await authorize();
    if (cancelDuringCi) {
      using watcher = Deno.watchFs(join(repo, "cargo-home"));
      const cancelled = rejects(
        () =>
          behavior.methods.integrate.execute(
            { skipCiRequest: "" },
            fixture.context,
          ),
        "cancelled",
      );
      const cancelOnCi = async () => {
        for await (const event of watcher) {
          if (event.paths.includes(counter)) {
            fixture.controller.abort(new Error("operator cancelled"));
            return;
          }
        }
      };
      await Promise.race([cancelOnCi(), cancelled]);
      await cancelled;
      equal(
        JSON.parse(await Deno.readTextFile(join(bin, "item.json"))).item.status,
        "waiting",
      );
      return;
    }
    await rejects(
      () =>
        behavior.methods.integrate.execute(
          { skipCiRequest: "" },
          fixture.context,
        ),
      "cargo x ci check failed: phases failed: test; tests: demo tests::flaky; exit 101; log: ",
    );
    const failed = await loadState(fixture.context);
    const [failure] = failed.mergeFailures!;
    equal(failed.mergeFailures!.length, 1);
    equal(failure.attemptId, failed.attempt!.id);
    equal(failure.phases, [
      { name: "lint", status: "passed" },
      { name: "test", status: "failed" },
    ]);
    equal(failure.failedTests, ["demo tests::flaky"]);
    equal(failure.exitCode, 101);
    equal(failure.logResource, `merge-log-${failure.attemptId}`);
    assert(
      (await Deno.readTextFile(failure.log!)).includes("tests::flaky"),
      "the merge-gate log is readable at the recorded path",
    );
    assert(
      fixture.files.get(failure.logResource)!.text.includes("tests::flaky"),
      "the Swamp log still receives the streamed output",
    );
    equal(
      failed.lastFailure,
      `Merge attempt ${failure.attemptId} failed: ${failure.summary}; log: ${failure.log}`,
    );
    // Retrying the failed attempt keeps the original evidence.
    await rejects(
      () =>
        behavior.methods.integrate.execute(
          { skipCiRequest: "" },
          fixture.context,
        ),
      "create a new attempt",
    );
    equal(await loadState(fixture.context), failed);
    await behavior.methods.repair.execute(
      { reason: "Fix the flaky test" },
      fixture.context,
    );
    const repaired = await loadState(fixture.context);
    equal(repaired.phase, "implementing");
    equal(repaired.mergeFailures, failed.mergeFailures);
    assert(
      repaired.lastFailure!.startsWith("Fix the flaky test\n\n") &&
        repaired.lastFailure!.includes(failure.log!),
      repaired.lastFailure,
    );
    await commit(worktree, "Fix the flake");
    await authorize();
    await behavior.methods.integrate.execute(
      { skipCiRequest: "" },
      fixture.context,
    );
    const merged = await loadState(fixture.context);
    equal(merged.phase, "merged");
    equal(merged.mergeFailures, failed.mergeFailures);
    equal(merged.receipt!.previousAttempts, [{
      attemptId: failure.attemptId,
      summary: failure.summary,
      log: failure.log,
    }]);
    equal(await Deno.readTextFile(counter), "2");
  } finally {
    for (const [name, value] of Object.entries(saved)) {
      if (value === undefined) Deno.env.delete(name);
      else Deno.env.set(name, value);
    }
    await Deno.remove(repo, { recursive: true });
  }
}

Deno.test("long Agenda workspace names produce stable bounded behavior names", async () => {
  const workspace = "a".repeat(64);
  const name = await issueName(workspace, Number.MAX_SAFE_INTEGER);
  assert(name.length <= 64);
  equal(name, await issueName(workspace, Number.MAX_SAFE_INTEGER));
  assert(name !== await issueName("b".repeat(64), Number.MAX_SAFE_INTEGER));
});

Deno.test("existing merge receipt is bound to stored attempt and commit evidence", async () => {
  const receipt = {
    attemptId: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalCommit: "a".repeat(40),
    rebasedCommit: "b".repeat(40),
    baseCommit: "c".repeat(40),
    mergedCommit: "b".repeat(40),
    worktree: "/tmp/issue-85",
    branch: "issue-85",
    ciStatus: "passed" as const,
    mergedAt: "2026-11-03T13:00:00.000Z",
  };
  const state: LifecycleState = {
    ...createState(issue),
    phase: "merged",
    receipt,
  };
  const raw = {
    ...receipt,
    status: "merged",
    issueKey: "default/85",
    issueDigest: issue.digest,
    ci: { status: "passed", command: ["cargo", "x", "ci", "check"] },
  };
  equal(normalizeReceipt(raw, state), receipt);
  await rejects(
    () =>
      normalizeReceipt({
        ...raw,
        attemptId: "b6da10b0-c980-4b82-b920-640238095f1a",
      }, state),
    "receipt",
  );
  await rejects(
    () => normalizeReceipt({ ...raw, originalCommit: "e".repeat(40) }, state),
    "receipt",
  );
  await rejects(
    () => normalizeReceipt({ ...raw, mergedCommit: "f".repeat(40) }, state),
    "receipt",
  );
  await rejects(
    () => normalizeReceipt({ ...raw, issueKey: "default/86" }, state),
    "different issue",
  );
});

Deno.test("failed merge receipts bind to the active attempt and keep gate evidence", async () => {
  const attempt = {
    id: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalHead: "a".repeat(40),
    startedAt: "2026-11-03T12:00:00.000Z",
  };
  const state: LifecycleState = {
    ...createState(issue),
    phase: "ready",
    attempt,
    implementation: { worktree: "/tmp/issue-85", branch: "issue-85" },
  };
  const raw = {
    status: "failed",
    attemptId: attempt.id,
    issueKey: "default/85",
    issueDigest: issue.digest,
    worktree: "/tmp/issue-85",
    branch: "issue-85",
    originalCommit: attempt.originalHead,
    baseCommit: "c".repeat(40),
    rebasedCommit: "b".repeat(40),
    failure: "cargo x ci check failed: phases failed: lint; exit 1; log: /x",
    timestamp: "2026-11-03T12:30:00+00:00",
    ci: {
      status: "failed",
      command: ["cargo", "x", "ci", "check"],
      log: "/x",
      exitCode: 1,
      phases: [{ name: "lint", status: "failed" }],
      failedTests: [],
      summary: "phases failed: lint; exit 1",
    },
  };
  equal(normalizeFailure(raw, state), {
    attemptId: attempt.id,
    at: "2026-11-03T12:30:00.000Z",
    originalCommit: attempt.originalHead,
    summary: "phases failed: lint; exit 1",
    failure: raw.failure,
    ciStatus: "failed",
    log: "/x",
    logResource: `merge-log-${attempt.id}`,
    exitCode: 1,
    phases: [{ name: "lint", status: "failed" }],
    failedTests: [],
  });
  // A failure before CI (a rebase conflict) has no gate details.
  const conflict = normalizeFailure({
    ...raw,
    failure: "git rebase failed",
    ci: { status: "not_run", command: ["cargo", "x", "ci", "check"] },
  }, state);
  equal([conflict.summary, conflict.log, conflict.phases], [
    "git rebase failed",
    undefined,
    [],
  ]);
  await rejects(
    () =>
      normalizeFailure({
        ...raw,
        attemptId: "b6da10b0-c980-4b82-b920-640238095f1a",
      }, state),
    "active attempt",
  );
  await rejects(
    () => normalizeFailure({ ...raw, worktree: "/tmp/other" }, state),
    "active attempt",
  );
  await rejects(
    () => normalizeFailure({ ...raw, issueKey: "default/86" }, state),
    "different issue",
  );
});

Deno.test("subprocess log failure waits for supervisor shutdown before releasing the caller", async () => {
  const repo = await Deno.makeTempDir({ prefix: "yinz-lifecycle-supervisor-" });
  try {
    const helper = join(repo, "scripts", "issue_lifecycle");
    await Deno.mkdir(helper, { recursive: true });
    await Deno.writeTextFile(
      join(helper, "git_ops.py"),
      `import json, pathlib, signal, sys
# Queue a termination that arrives between publishing readiness and waiting.
# A handler followed by pause() can sleep after the signal already arrived.
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
signal.alarm(30)
json.load(sys.stdin)
print("ready", file=sys.stderr, flush=True)
signal.sigwait({signal.SIGTERM})
pathlib.Path("stopped").write_text("reaped")
sys.exit(130)
`,
    );
    const { context } = fakeContext(repo);
    context.createFileWriter = () => ({
      writeStream: async (stream) => {
        const reader = stream.getReader();
        try {
          const chunk = await reader.read();
          assert(
            !chunk.done &&
              new TextDecoder().decode(chunk.value).includes("ready"),
          );
          throw new Error("Fixture log storage failed");
        } finally {
          reader.releaseLock();
        }
      },
    });
    await rejects(
      () => gitOperation(context, { action: "inspect" }, "fixture-log"),
      "Fixture log storage failed",
    );
    equal(await Deno.readTextFile(join(repo, "stopped")), "reaped");
  } finally {
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("synchronous log-writer creation failure also reaps the supervisor", async () => {
  const repo = await Deno.makeTempDir({ prefix: "yinz-lifecycle-log-create-" });
  try {
    const helper = join(repo, "scripts", "issue_lifecycle");
    await Deno.mkdir(helper, { recursive: true });
    await Deno.writeTextFile(
      join(helper, "git_ops.py"),
      `import pathlib, signal
watched = {signal.SIGTERM, signal.SIGALRM}
signal.pthread_sigmask(signal.SIG_BLOCK, watched)
signal.alarm(30)
if signal.sigwait(watched) == signal.SIGALRM:
    pathlib.Path("timed-out").touch()
`,
    );
    const { context } = fakeContext(repo);
    context.createFileWriter = () => {
      throw new Error("Fixture writer creation failed");
    };
    // Deno's resource sanitizer also verifies that no subprocess or pipe leaks.
    await rejects(
      () => gitOperation(context, { action: "inspect" }, "fixture-log"),
      "Fixture writer creation failed",
    );
    assert(!await exists(join(repo, "timed-out")));
  } finally {
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("review pair rejects direct verification before any subprocess", async () => {
  const { NO_VERIFICATION_EXTRAS, runVerification } = await import(
    "../_lib/verification.ts"
  );
  let state = transition(createState(issue), "triage", {
    classification: "feature",
    summary: "Fixture",
  });
  state = transition(state, "plan", {
    summary: "Fixture",
    steps: [{ id: "fix", description: "Fix", files: [] }],
    testingStrategy: "Focused",
    checks: [{ id: "fix", command: ["/usr/bin/true"], covers: ["fix"] }],
  });
  state = transition(state, "review_plan", { planVersion: 1, findings: [] });
  state = transition(state, "approve", {
    planVersion: 1,
    request: "Implement",
  });
  state = transition(state, "implement", {
    worktree: "/tmp/fixture",
    branch: "fixture",
  });
  state = transition(state, "review_code", {
    planVersion: 1,
    commit: "a".repeat(40),
    steps: [{ id: "fix", status: "implemented" }],
    findings: [],
  });
  for (const kind of ["missing", "stale", "blocking"] as const) {
    const test = kind === "missing" ? structuredClone(state) : withUx(state);
    if (kind === "stale") test.uxReview!.commit = "b".repeat(40);
    if (kind === "blocking") {
      test.uxReview!.findings = [{
        id: "ux",
        severity: "high",
        description: "User loses work",
      }];
    }
    const fixture = fakeContext("/tmp/fixture", test);
    let subprocesses = 0;
    let settingsReads = 0;
    await rejects(
      () =>
        runVerification(fixture.context, test, {
          reportAgendaStatus: () => Promise.resolve(),
          gitOperation: () => {
            subprocesses++;
            return Promise.resolve({});
          },
          id: () => "a6da10b0-c980-4b82-b920-640238095f1a",
          now: () => "2026-11-03T12:00:00.000Z",
          verificationSettings: () => {
            settingsReads++;
            return Promise.resolve(NO_VERIFICATION_EXTRAS);
          },
        }),
      kind === "blocking" ? "Present review findings" : "Current UX review",
    );
    equal(subprocesses, 0);
    equal(settingsReads, 0);
    equal(fixture.writes.length, 0);
  }
});

Deno.test("review pair guards unlanded legacy attempts but reconciles a landed merge receipt", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "agenda-bin");
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const head = "a".repeat(40);
    const state: LifecycleState = {
      ...createState(issue),
      phase: "ready",
      planVersion: 1,
      plan: {
        version: 1,
        summary: "Fixture",
        steps: [{ id: "fix", description: "Fix", files: [] }],
        testingStrategy: "Legacy",
      },
      approval: { planVersion: 1, request: "Implement" },
      implementation: { worktree: repo, branch: "fixture", head },
      codeReview: {
        planVersion: 1,
        commit: head,
        steps: [{ id: "fix", status: "implemented" }],
        findings: [],
      },
      mergeAuthorization: {
        planVersion: 1,
        commit: head,
        request: "Legacy authorization",
      },
      attempt: {
        id: "a6da10b0-c980-4b82-b920-640238095f1a",
        originalHead: head,
        startedAt: "2026-11-03T12:00:00.000Z",
      },
    };
    const log = join(repo, "operations.jsonl");
    const helper = join(repo, "scripts", "issue_lifecycle", "git_ops.py");
    for (
      const status of [
        "missing",
        "verified",
        "failed",
        "unreadable",
        "malformed",
        "merged",
      ]
    ) {
      await stubAgenda(repo, false, bin);
      const store = join(bin, "item.json");
      const record = JSON.parse(await Deno.readTextFile(store));
      record.item.status = "in-progress";
      await Deno.writeTextFile(store, JSON.stringify(record));
      const raw = {
        status,
        attemptId: state.attempt!.id,
        originalCommit: head,
        rebasedCommit: "b".repeat(40),
        mergedCommit: "b".repeat(40),
        baseCommit: "c".repeat(40),
        worktree: repo,
        branch: "fixture",
        issueKey: "default/85",
        issueDigest: issue.digest,
        mergedAt: "2026-11-03T13:00:00.000Z",
        ci: { status: "passed", command: ["cargo", "x", "ci", "check"] },
      };
      await Deno.writeTextFile(log, "");
      await Deno.writeTextFile(
        helper,
        `import json,sys\nfrom pathlib import Path\nrequest=json.load(sys.stdin)\nwith Path(${
          JSON.stringify(log)
        }).open("a") as f: f.write(request["action"]+"\\n")\nif request["action"] == "agenda-workspace":
 print(json.dumps({"workspace":"default"}))
 sys.exit(0)
if request["action"] == "inspect":
 print(json.dumps({"commonDir":${
          JSON.stringify(join(repo, ".git"))
        },"worktree":${
          JSON.stringify(repo)
        },"branch":"fixture","head":"${head}","main":"${head}","clean":True}))
 sys.exit(0)
if request["action"] == "bootstrap-fence":
 print("{}")
 sys.exit(0)
assert request["action"] == "receipt", request
if ${JSON.stringify(status)} == "unreadable":
 print(json.dumps({"error":"cannot read receipt"}))
 sys.exit(1)
print(${JSON.stringify(JSON.stringify(status === "malformed" ? {} : raw))})\n`,
      );
      const fixture = fakeContext(repo, state);
      if (status === "merged") {
        await behavior.methods.integrate.execute(
          { skipCiRequest: "" },
          fixture.context,
        );
        equal((await loadState(fixture.context)).phase, "merged");
        assert(!(await loadState(fixture.context)).uxReview);
      } else {
        await rejects(
          () =>
            behavior.methods.integrate.execute(
              { skipCiRequest: "" },
              fixture.context,
            ),
          status === "unreadable"
            ? "cannot read receipt"
            : status === "malformed"
            ? "status"
            : "Current UX review",
        );
        equal((await loadState(fixture.context)).attempt, state.attempt);
        equal(
          JSON.parse(await Deno.readTextFile(store)).item.status,
          "waiting",
        );
      }
      equal(
        await Deno.readTextFile(log),
        "agenda-workspace\ninspect\nbootstrap-fence\nreceipt\n",
      );
    }
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});

Deno.test("controller plan methods reject policy-violating checks before recording", async () => {
  const repo = await tempRepo();
  const previousPath = Deno.env.get("PATH");
  try {
    const bin = join(repo, "bin");
    await Deno.mkdir(bin);
    await stubAgenda(repo, false, bin);
    Deno.env.set("PATH", `${bin}:${previousPath ?? ""}`);
    const commit = "a".repeat(40);
    const plan = (command: string[]) => ({
      summary: "Add a marker",
      steps: [{ id: "marker", description: "Add marker", files: ["m.txt"] }],
      testingStrategy: "Inspect the marker",
      checks: [{ id: "contents", command, covers: ["marker"] }],
    });
    const triaged = transition(
      createState({ ...issue, digest: await digestIssue(issue) }),
      "triage",
      { classification: "bug", summary: "Confirmed reproduction" },
    );
    const draft = {
      summary: "The marker exists",
      constraints: [],
      steps: [{ id: "marker", description: "Write the marker" }],
    };
    const reviewing = fakeContext(repo, transition(triaged, "plan", draft));
    const correct = (command: string[]) =>
      behavior.methods.review_plan.execute({
        planVersion: 1,
        revisedPlan: draft,
        checks: plan(command).checks,
        findings: [],
      }, reviewing.context);
    await rejects(
      () => correct(["cargo", "x", "test"]),
      "violate repository test policy",
    );
    equal(reviewing.writes.length, 0);
    await correct(["grep", "-q", "marker", "m.txt"]);
    equal((await loadState(reviewing.context)).planReview?.planVersion, 2);
    let decided = transition(
      triaged,
      "plan",
      plan(["grep", "-c", "marker", "m.txt"]),
    );
    decided = transition(decided, "review_plan", {
      planVersion: 1,
      findings: [],
    });
    decided = transition(decided, "approve", {
      planVersion: 1,
      request: "Implement",
    });
    decided = transition(decided, "implement", {
      worktree: join(repo, "missing-worktree"),
      branch: "issue-85",
    });
    decided = transition(decided, "review_code", {
      planVersion: 1,
      commit,
      steps: [{ id: "marker", status: "implemented" }],
      findings: [{ id: "gap", severity: "medium", description: "Gap" }],
    });
    decided = withUx(decided);
    decided = transition(decided, "decide_review", {
      id: crypto.randomUUID(),
      reviewFingerprint: codeReviewFingerprint(decided),
      request: "Repair the gap",
      repair: [{ role: "review_code", findingId: "gap" }],
      ignore: [],
    });
    for (
      const [method, state] of [
        [behavior.methods.plan, triaged],
        [behavior.methods.plan_review_fixes, decided],
      ] as const
    ) {
      const fixture = fakeContext(repo, state);
      for (
        const command of [
          ["cargo", "x", "test"],
          ["sh", "-c", "grep -c marker m.txt"],
          ["env", "CARGO_TARGET_DIR=/tmp/t", "cargo", "x", "test", "-p", "a"],
        ]
      ) {
        await rejects(
          () => method.execute(plan(command) as never, fixture.context),
          'Plan checks violate repository test policy:\n- checks[0] (id "contents"): ',
        );
        equal(await loadState(fixture.context), state);
        equal(fixture.writes.length, 0);
      }
    }
    // A compliant plan records normally through the same method.
    const fixture = fakeContext(repo, triaged);
    await behavior.methods.plan.execute(
      plan(["cargo", "x", "test", "-p", "demo"]) as never,
      fixture.context,
    );
    equal((await loadState(fixture.context)).planVersion, 1);
  } finally {
    if (previousPath === undefined) Deno.env.delete("PATH");
    else Deno.env.set("PATH", previousPath);
    await Deno.remove(repo, { recursive: true });
  }
});
