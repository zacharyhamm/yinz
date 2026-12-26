import {
  createEvidenceMethods,
  type EvidenceContext,
} from "../issue_evidence.ts";
import {
  assignmentCore,
  assignmentEvidenceSchema,
  AssignmentSchema,
  canonical,
  evidenceDigest,
  EvidenceReceiptSchema,
  fillAssignedEvidence,
  type RoleEvidence,
  SubmissionSchema,
  SubmitArgsSchema,
  validateEvidence,
  validateReceipt,
} from "../_lib/issue_evidence.ts";
import {
  archiveReviews,
  codeReviewFingerprint,
  createState,
  transition,
} from "../_lib/lifecycle.ts";
import { assertSubmissionBackend } from "../_lib/runtime.ts";
import { AgentConfigSchema, promptDigest } from "../_lib/yinz_agent.ts";

function assert(value: unknown, message = "Assertion failed"): asserts value {
  if (!value) throw new Error(message);
}
function equal(a: unknown, b: unknown) {
  assert(canonical(a) === canonical(b), `${canonical(a)} != ${canonical(b)}`);
}
async function rejects(operation: () => unknown, text: string) {
  try {
    await operation();
  } catch (error) {
    assert(String(error).includes(text), String(error));
    return;
  }
  throw new Error(`Expected rejection containing ${text}`);
}
const issue = {
  workspace: "default",
  itemId: 85,
  text: "Fix issue",
  note: "Acceptance",
  digest: "d".repeat(64),
};
const taskId = "a6da10b0-c980-4b82-b920-000000000001";
const operationId = "a6da10b0-c980-4b82-b920-000000000002";
const head = "a".repeat(40);
const triage = { classification: "bug" as const, summary: "Reproduced" };
const plan = {
  summary: "Fix",
  steps: [{ id: "fix", description: "Fix source", files: ["src/lib.rs"] }],
  testingStrategy: "Focused",
  checks: [{
    id: "fix",
    command: ["cargo", "x", "test", "-p", "yinz-server"],
    covers: ["fix"],
  }],
};

const draft = {
  summary: "The caller sees failures",
  constraints: [],
  steps: [{ id: "fix", description: "Propagate command failures" }],
};

async function fixture(
  role: RoleEvidence["role"] = "triage",
  { withHistory = false, evidencePolicy, brief = false }: {
    brief?: boolean;
    withHistory?: boolean;
    evidencePolicy?: "medium-defects" | "brief-plan";
  } = {},
) {
  let state = createState(issue);
  if (role !== "triage") state = transition(state, "triage", triage);
  if (
    [
      "review_plan",
      "implement",
      "review_code",
      "review_ux",
      "plan_review_fixes",
      "implement_review_fixes",
    ].includes(role)
  ) {
    state = transition(state, "plan", brief ? draft : plan);
  }
  if (
    [
      "implement",
      "review_code",
      "review_ux",
      "plan_review_fixes",
      "implement_review_fixes",
    ].includes(role)
  ) {
    state = transition(state, "review_plan", { planVersion: 1, findings: [] });
    state = transition(state, "approve", {
      planVersion: 1,
      request: "Implement",
    });
    state = transition(state, "implement", {
      worktree: "/repo/issue",
      branch: "issue-85",
    });
  }
  if (
    ["review_ux", "plan_review_fixes", "implement_review_fixes"].includes(role)
  ) {
    state = transition(state, "review_code", {
      planVersion: 1,
      commit: head,
      steps: [{ id: "fix", status: "implemented" }],
      findings: [],
    });
  }
  if (["plan_review_fixes", "implement_review_fixes"].includes(role)) {
    state = transition(state, "review_ux", {
      planVersion: 1,
      commit: head,
      findings: [{
        id: "ux",
        severity: "medium",
        description: "Feedback needs repair",
      }],
      assessment: {
        impact: "material",
        summary: "Feedback gap",
        assessedPaths: ["cli.ts:1"],
        limitations: [],
      },
    });
    state = transition(state, "decide_review", {
      id: taskId,
      reviewFingerprint: codeReviewFingerprint(state),
      request: "Plan UX repairs",
      repair: [{ role: "review_ux", findingId: "ux" }],
      ignore: [],
    });
    if (role === "implement_review_fixes") {
      state = transition(state, "plan_review_fixes", plan);
      state = transition(state, "approve_review_fixes", {
        id: taskId,
        handoffId: taskId,
        request: "Implement UX repairs",
      });
    }
  }
  if (withHistory) archiveReviews(state, "Earlier review", "review_code");
  const prompt = "Investigate once and submit through Swamp";
  const task = {
    id: taskId,
    behaviorName: `issue-agent-${taskId}`,
    role,
    before: state,
    evidencePolicy,
    config: AgentConfigSchema.parse({
      session: "dev",
      kind: "codex",
      cwd: "/repo/issue",
    }),
    status: "running",
    prompt,
    promptDigest: await promptDigest(prompt),
    ...([
        "review_code",
        "review_ux",
        "plan_review_fixes",
        "implement_review_fixes",
      ].includes(role)
      ? { reviewCommit: head }
      : {}),
  };
  const parent = {
    modelId: "parent-id",
    definition: { name: "issue-default-85" },
  };
  const core = assignmentCore(parent, task, "/repo/control");
  const assignment = AssignmentSchema.parse({
    ...core,
    digest: evidenceDigest(core),
    promptDigest: task.promptDigest,
  });
  const target = {
    protocol: 1,
    behaviorName: `issue-evidence-${taskId}`,
    controlDir: "/repo/control",
    assignmentDigest: assignment.digest,
  };
  const parents = new Map<string, unknown>([["state", state], ["agent-task", {
    ...task,
    submission: target,
  }]]);
  const records = new Map<string, unknown>();
  const writes: unknown[] = [];
  const controls = {
    failWrite: false,
    agenda: issue,
    clean: true,
    head,
    branch: "issue-85",
  };
  const context: EvidenceContext = {
    repoDir: "/repo/control",
    definition: { name: target.behaviorName },
    signal: new AbortController().signal,
    createFileWriter: () => {
      throw new Error("Submission cannot write command logs");
    },
    readResource: (name) =>
      Promise.resolve(structuredClone(records.get(name) ?? null)),
    writeResource: (_spec, name, value) => {
      if (controls.failWrite) {
        controls.failWrite = false;
        return Promise.reject(new Error("Write interrupted"));
      }
      records.set(name, structuredClone(value));
      writes.push(structuredClone(value));
      return Promise.resolve({ name });
    },
    dataRepository: {
      getContent: (type, name, resource) => {
        equal(type, "@yinz/issue-lifecycle");
        equal(name, parent.modelId);
        const value = parents.get(resource);
        return Promise.resolve(
          value == null
            ? null
            : new TextEncoder().encode(JSON.stringify(value)),
        );
      },
    },
  };
  const methods = createEvidenceMethods({
    realPath: (p) => Promise.resolve(p),
    now: () => "2026-11-08T18:00:00.000Z",
    readAgenda: () => Promise.resolve(controls.agenda),
    inspect: () =>
      Promise.resolve({
        commonDir: "/repo/.git",
        worktree: "/repo/issue",
        branch: controls.branch,
        head: controls.head,
        main: head,
        clean: controls.clean,
      }),
  });
  await methods.open.execute({ assignment }, context);
  const evidence: Record<RoleEvidence["role"], unknown> = {
    triage,
    plan,
    review_plan: { planVersion: 1, findings: [] },
    implement: { summary: "Implemented", commit: head },
    plan_review_fixes: plan,
    implement_review_fixes: { summary: "Repaired", commit: head },
    review_ux: {
      planVersion: 1,
      commit: head,
      findings: [],
      assessment: {
        impact: "no_material_impact",
        summary: "Caller use is unchanged",
        assessedPaths: ["src/lib.rs caller"],
        limitations: [],
      },
    },
    review_code: {
      planVersion: 1,
      commit: head,
      steps: [{ id: "fix", status: "implemented" }],
      findings: [],
    },
  };
  const input = (value: unknown = evidence[role]) =>
    SubmitArgsSchema.parse({
      taskId,
      assignmentDigest: assignment.digest,
      role,
      evidence: value,
    });
  const submit = (value?: unknown) =>
    methods.submit.execute(input(value), context);
  return {
    methods,
    context,
    assignment,
    task,
    target,
    parents,
    records,
    writes,
    controls,
    input,
    submit,
  };
}

for (
  const role of [
    "triage",
    "plan",
    "review_plan",
    "implement",
    "review_code",
    "review_ux",
    "plan_review_fixes",
    "implement_review_fixes",
  ] as const
) {
  Deno.test(`${role} evidence is validated and acknowledged in one Swamp resource`, async () => {
    const h = await fixture(role);
    await h.submit();
    const saved = SubmissionSchema.parse(h.records.get("submission"));
    assert(saved.status === "accepted");
    equal(saved.receipt.payload.role, role);
    equal(saved.receipt.taskId, taskId);
    equal(h.writes.length, 2);
    // No parent writes: submission authority cannot grant approval or merge.
    equal(
      (h.parents.get("agent-task") as { status: string }).status,
      "running",
    );
  });
}

Deno.test("legacy accepted repair receipts recover without new archives and retain bound history", async () => {
  for (const withHistory of [false, true]) {
    const h = await fixture("implement_review_fixes", { withHistory });
    const payload = {
      role: "implement_review_fixes" as const,
      evidence: { summary: "Repaired", commit: head },
    };
    // Reconstruct the legacy saved transition independently of receipt replay.
    const next = transition(
      h.assignment.before,
      payload.role,
      payload.evidence,
    );
    assert(
      next.reviewHistory!.length >
        (h.assignment.before.reviewHistory?.length ?? 0),
    );
    if (withHistory) {
      next.reviewHistory = structuredClone(h.assignment.before.reviewHistory!);
    } else {
      delete next.reviewHistory;
    }
    const receipt = {
      taskId,
      assignmentDigest: h.assignment.digest,
      payloadDigest: evidenceDigest(payload),
      acceptedAt: "2026-11-08T18:00:00.000Z",
      payload,
      next,
    };
    equal(validateEvidence(h.assignment, payload).next, next);
    equal(validateReceipt(h.assignment, receipt), receipt);
    h.records.set("submission", {
      status: "accepted",
      assignment: h.assignment,
      receipt,
    });
    const writes = h.writes.length;
    await h.submit();
    equal(h.writes.length, writes);
    const saved = SubmissionSchema.parse(h.records.get("submission"));
    assert(saved.status === "accepted");
    equal(saved.receipt, receipt);
    for (
      const patch of [
        { next: { ...next, planVersion: 2 } },
        { next: { ...next, reviewHistory: [] } },
        { payloadDigest: "f".repeat(64) },
        { assignmentDigest: "f".repeat(64) },
        { taskId: operationId },
      ]
    ) {
      await rejects(
        () => validateReceipt(h.assignment, { ...receipt, ...patch }),
        "original assignment",
      );
    }
    await rejects(
      () =>
        validateReceipt({
          ...h.assignment,
          before: { ...h.assignment.before, planVersion: 2 },
        }, receipt),
      "assignment digest",
    );
  }
});

Deno.test("invalid or truncated submission is rejected before acceptance and corrected with the same assignment", async () => {
  const h = await fixture("review_plan");
  await rejects(() => JSON.parse('{"findings":['), "JSON");
  await rejects(
    () =>
      h.submit({
        planVersion: 1,
        findings: [{
          id: "gap",
          severity: "high",
          description: "Missing evidence",
        }],
      }),
    "needs a requirement",
  );
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  await h.submit();
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "accepted");
});

Deno.test("duplicate submission preserves the original receipt without writes and changed evidence conflicts", async () => {
  const h = await fixture();
  await h.submit();
  const original = structuredClone(h.records.get("submission"));
  // Simulate losing the first command's acknowledgement, then replaying it.
  await h.submit({
    summary: triage.summary,
    classification: triage.classification,
  });
  equal(h.writes.length, 2);
  equal(h.records.get("submission"), original);
  await rejects(
    () => h.submit({ ...triage, summary: "Different" }),
    "Submission conflict",
  );
  equal(h.records.get("submission"), original);
});

Deno.test("failed persistence cannot acknowledge evidence and retries preserve the assignment", async () => {
  const h = await fixture();
  h.controls.failWrite = true;
  await rejects(h.submit, "Write interrupted");
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  await h.submit();
  const saved = SubmissionSchema.parse(h.records.get("submission"));
  assert(saved.status === "accepted");
  equal(saved.assignment, h.assignment);
});

Deno.test("task role, prompt, requirements, generation, plan and rollback changes fence submissions", async () => {
  for (
    const change of [
      "task",
      "role",
      "prompt",
      "requirements",
      "generation",
      "plan",
      "rollback",
    ] as const
  ) {
    const h = await fixture();
    const parent = h.parents.get("agent-task") as Record<string, unknown>;
    const state = structuredClone(h.task.before);
    if (change === "task") parent.id = operationId;
    if (change === "role") parent.role = "plan";
    if (change === "prompt") parent.prompt = "Substituted instructions";
    if (change === "requirements") {
      h.controls.agenda = { ...issue, digest: "e".repeat(64) };
    }
    if (change === "generation") {
      state.planningContext = {
        generation: 1,
        initialPlanVersion: 0,
        automaticRevisionConsumed: false,
        userFeedback: [],
        history: [],
        adjudications: [],
        acceptedDecisions: [],
      };
    }
    if (change === "plan") state.planVersion++;
    if (change === "rollback") state.rollbackId = operationId;
    h.parents.set("state", state);
    await rejects(
      h.submit,
      change === "requirements" ? "requirements changed" : "stale",
    );
    equal(h.writes.length, 1);
  }
});

Deno.test("worker cannot submit another role, task, digest or controller mutation", async () => {
  const h = await fixture();
  await rejects(
    () =>
      h.methods.submit.execute(
        { ...h.input(), taskId: operationId },
        h.context,
      ),
    "different assignment",
  );
  await rejects(
    () =>
      h.methods.submit.execute({
        ...h.input(),
        assignmentDigest: "e".repeat(64),
      }, h.context),
    "different assignment",
  );
  await rejects(
    () =>
      h.methods.submit.execute(
        SubmitArgsSchema.parse({ ...h.input(), role: "plan", evidence: plan }),
        h.context,
      ),
    "role does not match",
  );
  await rejects(
    () => SubmitArgsSchema.parse({ ...h.input(), approve: true }),
    "Unrecognized key",
  );
  equal(h.writes.length, 1);
});

Deno.test("code evidence binds a clean branch and the dispatched reviewed commit", async () => {
  for (const role of ["review_code", "review_ux"] as const) {
    for (const change of ["dirty", "branch", "head", "reviewed"] as const) {
      const h = await fixture(role);
      if (change === "dirty") h.controls.clean = false;
      if (change === "branch") h.controls.branch = "other";
      if (change === "head") h.controls.head = "b".repeat(40);
      const evidence = {
        ...h.input().evidence,
        ...(change === "reviewed" ? { commit: "b".repeat(40) } : {}),
      };
      await rejects(
        () => h.submit(evidence),
        change === "reviewed" ? "different commit" : "clean issue branch",
      );
      equal(h.writes.length, 1);
    }
  }
});

Deno.test("controller supersession fences late submissions and retains earlier receipts", async () => {
  for (const accepted of [false, true]) {
    const h = await fixture();
    const args = { taskId, assignmentDigest: h.assignment.digest, operationId };
    await rejects(
      () => h.methods.supersede.execute(args, h.context),
      "durable controller",
    );
    if (accepted) await h.submit();
    const previous = SubmissionSchema.parse(h.records.get("submission"));
    h.parents.set("recovery", {
      id: operationId,
      status: "pending",
      task: { id: taskId },
    });
    await h.methods.supersede.execute(args, h.context);
    const saved = SubmissionSchema.parse(h.records.get("submission"));
    assert(saved.status === "superseded");
    if (previous.status === "accepted") equal(saved.receipt, previous.receipt);
    const writes = h.writes.length;
    await h.methods.supersede.execute(args, h.context);
    equal(h.writes.length, writes);
    await rejects(h.submit, "superseded");
  }
});

Deno.test("pending recovery and discard intents reject new evidence before parent state changes", async () => {
  for (const discard of [false, true]) {
    const h = await fixture();
    if (discard) {
      (h.parents.get("agent-task") as Record<string, unknown>).discard = {
        request: "Discard",
        confirmedStopped: true,
      };
    } else h.parents.set("recovery", { status: "pending" });
    await rejects(h.submit, "no longer accepting");
    equal(h.writes.length, 1);
  }
});

Deno.test("submission preflight rejects a shared writer lease before launching workers", async () => {
  assertSubmissionBackend({ type: "filesystem", healthy: true });
  assertSubmissionBackend({ type: "filesystem", healthy: true, format: 2 });
  for (
    const input of [{ type: "filesystem", healthy: true, format: 3 }, {
      type: "s3",
      healthy: true,
    }, { type: "filesystem", healthy: false }]
  ) {
    await rejects(
      () => assertSubmissionBackend(input),
      "No worker was launched",
    );
  }
});

Deno.test("UX evidence persistence replay conflicts and supersession retain original assignment", async () => {
  const h = await fixture("review_ux");
  h.controls.failWrite = true;
  await rejects(h.submit, "Write interrupted");
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  await h.submit();
  const accepted = SubmissionSchema.parse(h.records.get("submission"));
  assert(accepted.status === "accepted");
  equal(accepted.assignment, h.assignment);
  await h.submit();
  equal(h.records.get("submission"), accepted);
  const payload = h.input().evidence as Extract<
    RoleEvidence,
    { role: "review_ux" }
  >["evidence"];
  await rejects(
    () =>
      h.submit({
        ...payload,
        assessment: { ...payload.assessment, summary: "Changed assessment" },
      }),
    "Submission conflict",
  );
  h.parents.set("recovery", {
    id: operationId,
    status: "pending",
    task: { id: taskId },
  });
  await h.methods.supersede.execute({
    taskId,
    assignmentDigest: h.assignment.digest,
    operationId,
  }, h.context);
  const old = SubmissionSchema.parse(h.records.get("submission"));
  assert(old.status === "superseded");
  equal(old.receipt, accepted.receipt);
  await rejects(h.submit, "superseded");
});

Deno.test("UX assignments reject changed requirements state plan role and pending recovery", async () => {
  for (
    const change of [
      "requirements",
      "plan",
      "rollback",
      "role",
      "task",
      "recovery",
      "discard",
    ] as const
  ) {
    const h = await fixture("review_ux");
    if (change === "requirements") {
      h.controls.agenda = { ...issue, digest: "e".repeat(64) };
    }
    if (change === "plan") {
      h.parents.set("state", { ...h.task.before, planVersion: 2 });
    }
    if (change === "rollback") {
      h.parents.set("state", { ...h.task.before, rollbackId: operationId });
    }
    const parent = h.parents.get("agent-task") as Record<string, unknown>;
    if (change === "role") parent.role = "review_code";
    if (change === "task") parent.id = operationId;
    if (change === "recovery") h.parents.set("recovery", { status: "pending" });
    if (change === "discard") {
      parent.discard = { request: "Discard", confirmedStopped: true };
    }
    await rejects(
      h.submit,
      ["recovery", "discard"].includes(change)
        ? "no longer accepting"
        : change === "requirements"
        ? "requirements changed"
        : "stale",
    );
    equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  }
  const h = await fixture("review_ux");
  await rejects(
    () =>
      h.methods.submit.execute({
        ...h.input(),
        assignmentDigest: "e".repeat(64),
      }, h.context),
    "different assignment",
  );
  await rejects(
    () => h.submit({ ...h.input().evidence, planVersion: 2 }),
    "current plan version",
  );
});

Deno.test("plan and repair-plan submissions reject policy-violating checks and stay open", async () => {
  for (const role of ["plan", "plan_review_fixes"] as const) {
    const h = await fixture(role);
    for (
      const command of [
        ["cargo", "x", "test"],
        ["sh", "-c", "cargo x test -p yinz-server"],
      ]
    ) {
      await rejects(
        () =>
          h.submit({
            ...plan,
            checks: [{ id: "fix", command, covers: ["fix"] }],
          }),
        'Plan checks violate repository test policy:\n- checks[0] (id "fix"): ',
      );
      equal(
        SubmissionSchema.parse(h.records.get("submission")).status,
        "open",
      );
      equal(h.writes.length, 1);
    }
    await h.submit();
    equal(
      SubmissionSchema.parse(h.records.get("submission")).status,
      "accepted",
    );
  }
});

Deno.test("repair submissions may add focused checks; policy violations stay open", async () => {
  const h = await fixture("implement_review_fixes");
  const repaired = h.input().evidence as Record<string, unknown>;
  await rejects(
    () =>
      h.submit({
        ...repaired,
        checks: [{
          id: "repair",
          command: ["cargo", "x", "test"],
          covers: ["review_ux/ux"],
        }],
      }),
    'Plan checks violate repository test policy:\n- checks[0] (id "repair"): ',
  );
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  await rejects(
    () =>
      h.submit({
        ...repaired,
        checks: [{ ...plan.checks[0], covers: ["review_ux/ux"] }],
      }),
    "reuses an approved plan check ID",
  );
  equal(SubmissionSchema.parse(h.records.get("submission")).status, "open");
  await h.submit({
    ...repaired,
    checks: [{
      id: "repair",
      command: ["cargo", "x", "test", "-p", "yinz-server", "repair"],
      covers: ["review_ux/ux"],
    }],
  });
  equal(
    SubmissionSchema.parse(h.records.get("submission")).status,
    "accepted",
  );
});

Deno.test("accepted receipts with legacy checks and medium findings still replay and import", async () => {
  for (const role of ["plan", "plan_review_fixes", "review_plan"] as const) {
    const h = await fixture(role);
    const legacy = role === "review_plan"
      ? {
        planVersion: 1,
        findings: [{
          id: "legacy",
          severity: "medium",
          description: "Older finding without a trigger",
        }],
      }
      : {
        ...plan,
        checks: [{
          id: "fix",
          command: ["sh", "-c", "cargo x test"],
          covers: ["fix"],
        }],
      };
    const validated = validateEvidence(h.assignment, {
      role,
      evidence: legacy,
    });
    const receipt = EvidenceReceiptSchema.parse({
      taskId,
      assignmentDigest: h.assignment.digest,
      payloadDigest: evidenceDigest(validated.payload),
      acceptedAt: "2026-11-08T18:00:00.000Z",
      ...validated,
    });
    h.records.set(
      "submission",
      SubmissionSchema.parse({
        status: "accepted",
        assignment: h.assignment,
        receipt,
      }),
    );
    equal(validateReceipt(h.assignment, receipt), receipt);
    equal(await h.submit(legacy), { dataHandles: [] });
    equal(h.writes.length, 1);
  }
});

Deno.test("review evidence may omit planVersion and commit; the assignment fills them", async () => {
  for (const role of ["review_plan", "review_code", "review_ux"] as const) {
    const h = await fixture(role);
    const full = h.input().evidence as Record<string, unknown>;
    const { planVersion: _version, commit: _commit, ...omitted } = full;
    const raw = { role, evidence: omitted };
    const filled = fillAssignedEvidence(h.assignment, raw);
    equal(raw, { role, evidence: omitted });
    equal(filled, { role, evidence: full });
    await h.submit(omitted);
    const saved = SubmissionSchema.parse(h.records.get("submission"));
    assert(saved.status === "accepted");
    const evidence = saved.receipt.payload.evidence as Record<string, unknown>;
    equal(evidence.planVersion, 1);
    if (role !== "review_plan") equal(evidence.commit, head);
    equal(
      saved.receipt.payloadDigest,
      evidenceDigest({ role, evidence: full }),
    );
    // Explicit equal values are an identical replay.
    equal(await h.submit(full), { dataHandles: [] });
    equal(h.writes.length, 2);
    equal(validateReceipt(h.assignment, saved.receipt), saved.receipt);
  }
  for (const role of ["review_plan", "review_code", "review_ux"] as const) {
    const h = await fixture(role);
    await rejects(
      () => h.submit({ ...h.input().evidence, planVersion: 2 }),
      "Evidence must reference the current plan version (assigned 1, submitted 2)",
    );
    if (role !== "review_plan") {
      await rejects(
        () => h.submit({ ...h.input().evidence, commit: "b".repeat(40) }),
        "Pane reviewed a different commit than the dispatched task",
      );
    }
    equal(h.writes.length, 1);
  }
});

Deno.test("implementation commit stays required", async () => {
  for (const role of ["implement", "implement_review_fixes"] as const) {
    const h = await fixture(role);
    await rejects(
      () =>
        h.methods.submit.execute({
          taskId,
          assignmentDigest: h.assignment.digest,
          role,
          evidence: { summary: "Implemented" },
        } as never, h.context),
      "commit",
    );
    await rejects(
      () => h.submit({ summary: "Implemented" }),
      "commit",
    );
    equal(h.writes.length, 1);
  }
});

Deno.test("submit arguments stay strict while receipts keep requiring assigned values", async () => {
  const h = await fixture("review_code");
  const { planVersion: _version, commit: _commit, ...omitted } = h.input()
    .evidence as Record<string, unknown>;
  SubmitArgsSchema.parse({ ...h.input(), evidence: omitted });
  await rejects(
    () => SubmitArgsSchema.parse({ ...h.input(), extra: true }),
    "Unrecognized key",
  );
  await rejects(
    () =>
      SubmitArgsSchema.parse({
        ...h.input(),
        evidence: { ...omitted, approved: true },
      }),
    "Unrecognized key",
  );
  await h.submit(omitted);
  const saved = SubmissionSchema.parse(h.records.get("submission"));
  assert(saved.status === "accepted");
  const { planVersion: _p, ...missing } = saved.receipt.payload
    .evidence as Record<string, unknown>;
  await rejects(
    () =>
      EvidenceReceiptSchema.parse({
        ...saved.receipt,
        payload: { role: "review_code", evidence: missing },
      }),
    "planVersion",
  );
});

Deno.test("pending legacy reviewers can submit medium findings without a trigger", async () => {
  for (const role of ["review_plan", "review_code", "review_ux"] as const) {
    const h = await fixture(role);
    await h.submit({
      ...h.input().evidence,
      findings: [{
        id: "legacy",
        severity: "medium",
        description: "Earlier failure lost",
      }],
    });
    const saved = SubmissionSchema.parse(h.records.get("submission"));
    assert(saved.status === "accepted");
    equal(validateReceipt(h.assignment, saved.receipt), saved.receipt);
  }
});

Deno.test("new medium findings require a demonstrated failure and block plan approval", async () => {
  const h = await fixture("review_plan", { evidencePolicy: "medium-defects" });
  const finding = {
    id: "data",
    severity: "medium",
    description: "Second check masks a failed first check",
  };
  const review = { planVersion: 1, findings: [finding] };
  await rejects(() => h.submit(review), "trigger");
  const demonstrated = {
    ...finding,
    mechanism: "Run a failing check then a passing check",
    evidence: ["checks.ts:20"],
  };
  await h.submit({ ...review, findings: [demonstrated] });
  const submission = SubmissionSchema.parse(h.records.get("submission"));
  assert(submission.status === "accepted");
  await rejects(
    () =>
      validateReceipt(h.assignment, {
        ...submission.receipt,
        payload: { role: "review_plan", evidence: review },
      }),
    "trigger",
  );
  await rejects(
    () =>
      validateReceipt(
        { ...h.assignment, evidencePolicy: undefined },
        submission.receipt,
      ),
    "assignment digest",
  );
  await rejects(
    () =>
      transition(submission.receipt.next, "approve", {
        planVersion: 1,
        request: "Implement",
      }),
    "Resolve blocking findings",
  );
});

Deno.test("brief reviews accept only evidenced blockers and reserve resolutions for adjudication", async () => {
  const reviewer = await fixture("review_plan", {
    brief: true,
    evidencePolicy: "brief-plan",
  });
  const review = { planVersion: 1, revisedPlan: draft, checks: plan.checks };
  const finding = {
    id: "guard",
    severity: "critical",
    description: "The caller misses the failure",
  };
  const resolved = { ...finding, resolution: "Add a guard" };
  const blocker = {
    ...finding,
    severity: "medium",
    requirement: "Report failed commands",
    mechanism: "The next command overwrites the failed exit status",
    evidence: ["checks.ts:20"],
  };
  for (
    const [invalid, message] of [
      [resolved, "resolution"],
      [{ ...blocker, resolution: "Add a guard" }, "resolution"],
      [{ ...blocker, requirement: undefined }, "requirement"],
      [{ ...blocker, mechanism: "" }, "mechanism"],
      [{ ...blocker, evidence: [] }, "evidence"],
      [{ ...blocker, severity: "low" }, "severity"],
    ] as const
  ) {
    const input = { ...review, findings: [invalid] };
    await rejects(() => reviewer.submit(input), message);
    await rejects(
      () => transition(reviewer.assignment.before, "review_plan", input),
      message,
    );
  }
  equal(
    SubmissionSchema.parse(reviewer.records.get("submission")).status,
    "open",
  );
  await reviewer.submit({ ...review, findings: [blocker] });
  const saved = SubmissionSchema.parse(reviewer.records.get("submission"));
  assert(saved.status === "accepted");
  const { next } = validateReceipt(reviewer.assignment, saved.receipt);
  await rejects(
    () => transition(next, "approve", { planVersion: 2, request: "Implement" }),
    "Resolve blocking findings",
  );

  // Preserve the schema bound to an earlier brief assignment's manifest,
  // while still rejecting self-resolved findings on submission.
  const earlier = await fixture("review_plan", {
    brief: true,
    evidencePolicy: "medium-defects",
  });
  const selfResolved = { ...review, findings: [resolved] };
  assignmentEvidenceSchema(earlier.assignment, true).parse(selfResolved);
  await rejects(() => earlier.submit(selfResolved), "resolution");

  const legacy = await fixture("review_plan", {
    evidencePolicy: "medium-defects",
  });
  await legacy.submit({ planVersion: 1, findings: [resolved] });
  const prior = SubmissionSchema.parse(legacy.records.get("submission"));
  assert(prior.status === "accepted");
  equal(validateReceipt(legacy.assignment, prior.receipt), prior.receipt);
});

Deno.test("brief assignments reject detailed evidence and require a single checked revision", async () => {
  const planner = await fixture("plan", { evidencePolicy: "brief-plan" });
  await rejects(() => planner.submit(plan), "constraints");
  await planner.submit(draft);
  const reviewer = await fixture("review_plan", {
    brief: true,
    evidencePolicy: "brief-plan",
  });
  const review = { revisedPlan: draft, findings: [], checks: plan.checks };
  await rejects(() => reviewer.submit({ findings: [] }), "revisedPlan");
  await rejects(
    () => reviewer.submit({ ...review, planVersion: 2 }),
    "current plan version",
  );
  await rejects(() => reviewer.submit({ ...review, checks: [] }), "checks");
  await rejects(
    () =>
      reviewer.submit({
        ...review,
        checks: [{ ...plan.checks[0], covers: ["missing"] }],
      }),
    "unknown plan steps",
  );
  await rejects(
    () =>
      reviewer.submit({
        ...review,
        checks: [{ ...plan.checks[0], command: ["cargo", "x", "test"] }],
      }),
    "violate repository test policy",
  );
  equal(
    SubmissionSchema.parse(reviewer.records.get("submission")).status,
    "open",
  );
  await reviewer.submit(review);
  await reviewer.submit(review);
  const saved = SubmissionSchema.parse(reviewer.records.get("submission"));
  assert(saved.status === "accepted");
  const { next } = validateReceipt(reviewer.assignment, saved.receipt);
  equal(next.plan, { ...draft, checks: plan.checks, version: 2 });
  equal(next.planReview, { planVersion: 2, findings: [] });
  await rejects(
    () => transition(next, "review_plan", { ...review, planVersion: 2 }),
    "already had its correctness pass",
  );
  await rejects(
    () => transition(next, "approve", { planVersion: 1, request: "Implement" }),
    "current plan version",
  );
});
