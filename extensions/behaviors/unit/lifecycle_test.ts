import {
  activeFollowUps,
  activeReviewFix,
  adoptedPlan,
  ADOPTION_SKIPS,
  carriedIgnores,
  codeReviewFingerprint,
  completeAgenda,
  createState,
  describeVerificationFailure,
  digestIssue,
  effectivePlanFindings,
  type Issue,
  type LifecycleState,
  LifecycleStepSchema,
  mergeGate,
  pendingReviewFindings,
  previousPlanFindings,
  priorFindingObligations,
  priorImplementationFindings,
  readAgenda,
  RebaseProbeSchema,
  recordMergeFailure,
  refreshImpact,
  refreshIssue,
  reopenAgenda,
  reviewFingerprint,
  reviewScope,
  rollbackState,
  setAgendaWorkStatus,
  transition,
  validatePlanReview,
  verificationFailureItems,
  verificationPlan,
  VerificationSchema,
} from "../_lib/lifecycle.ts";
import { automaticOutcome } from "../_lib/issue_completion.ts";
import { memoryDiffStore } from "../_lib/review_diffs.ts";
import { compactState } from "../_lib/state_compaction.ts";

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
function rejects(fn: () => unknown, message: string): void {
  try {
    fn();
  } catch (error) {
    assert(
      error instanceof Error && error.message.includes(message),
      String(error),
    );
    return;
  }
  throw new Error(`Expected rejection containing: ${message}`);
}
async function rejectsAsync(
  fn: () => Promise<unknown>,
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

const head = "a".repeat(40);
const changedHead = "b".repeat(40);
const issue: Issue = {
  workspace: "default",
  itemId: 85,
  text: "Fix issue",
  note: "Acceptance criteria",
  digest: "c".repeat(64),
};
const plan = {
  summary: "Fix the behavior and document it",
  steps: [
    { id: "fix", description: "Fix the implementation", files: ["src/lib.rs"] },
    { id: "docs", description: "Document the behavior", files: ["README.md"] },
  ],
  testingStrategy: "Run the affected crate tests",
  checks: [
    {
      id: "crate",
      command: ["cargo", "x", "test", "-p", "demo"],
      covers: ["fix"],
    },
    { id: "docs", command: ["test", "-s", "README.md"], covers: ["docs"] },
  ],
};
function verification(
  state: LifecycleState,
  outcomes: { exitCode: number | null; worktreeUnchanged?: boolean }[] = [
    { exitCode: 0 },
    { exitCode: 0 },
  ],
  commit = head,
) {
  const id = "b6da10b0-c980-4b82-b920-640238095f1a";
  const checks = state.plan!.checks!.map((check, index) => {
    const { exitCode, worktreeUnchanged = true } = outcomes[index];
    return {
      ...check,
      exitCode,
      durationMs: 1500,
      log: `check-log-${id}-${check.id}`,
      worktreeUnchanged,
      status: exitCode === 0 && worktreeUnchanged ? "passed" : "failed",
    };
  });
  return {
    verification: {
      id,
      planVersion: state.plan!.version,
      commit,
      branch: state.implementation!.branch,
      startedAt: "2026-11-03T11:00:00.000Z",
      finishedAt: "2026-11-03T11:05:00.000Z",
      status: checks.every((check) => check.status === "passed")
        ? "passed"
        : "failed",
      checks,
    },
  };
}
function reviewed(): LifecycleState {
  return withUx(transition(implementing(), "review_code", review));
}
function verified(): LifecycleState {
  const state = reviewed();
  return transition(state, "verify", verification(state));
}
const review = {
  planVersion: 1,
  commit: head,
  steps: [{ id: "fix", status: "implemented" }, {
    id: "docs",
    status: "implemented",
  }],
  findings: [],
};
function planned(): LifecycleState {
  let state = transition(createState(issue), "triage", {
    classification: "bug",
    summary: "Confirmed reproduction",
  });
  state = transition(state, "plan", plan);
  return state;
}
function implementing(): LifecycleState {
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [],
  });
  state = transition(state, "approve", {
    planVersion: 1,
    request: "Implement this plan",
  });
  return transition(state, "implement", {
    worktree: "/tmp/issue-85",
    branch: "issue-85",
  });
}
function ready(): LifecycleState {
  return transition(verified(), "ready", {
    commit: head,
    mergeRequest: "Merge this issue",
  });
}

function done(): LifecycleState {
  const attempt = {
    id: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalHead: head,
    startedAt: "2026-11-03T12:00:00.000Z",
  };
  const state = transition(ready(), "begin_merge", { attempt });
  return transition(
    transition(state, "merged", {
      receipt: {
        attemptId: attempt.id,
        originalCommit: head,
        rebasedCommit: changedHead,
        baseCommit: "d".repeat(40),
        mergedCommit: changedHead,
        worktree: state.implementation!.worktree,
        branch: state.implementation!.branch,
        ciStatus: "passed",
        mergedAt: "2026-11-03T12:10:00.000Z",
      },
    }),
    "done",
    { outcomeMet: true, summary: "Delivered" },
  );
}

Deno.test("every lifecycle step can be restarted while retaining only prerequisite evidence", () => {
  const original = done();
  const snapshot = structuredClone(original);
  const id = "a6da10b0-c980-4b82-b920-640238095f1b";
  const fields = [
    "classification",
    "plan",
    "planReview",
    "approval",
    "implementation",
    "codeReview",
    "uxReview",
    "mergeAuthorization",
    "receipt",
  ] as const;
  for (const [index, step] of LifecycleStepSchema.options.entries()) {
    const state = rollbackState(original, step, id);
    equal(state.planVersion, original.planVersion);
    equal(state.rollbackId, id);
    equal(state.implementation?.worktree, original.implementation?.worktree);
    equal(state.implementation?.branch, original.implementation?.branch);
    assert(!state.outcome && !state.attempt && !state.lastFailure);
    for (const [fieldIndex, field] of fields.entries()) {
      // Worktree ownership survives rollback; already-landed merges are retained for retries.
      if (field === "implementation" || (field === "receipt" && index >= 8)) {
        continue;
      }
      equal(Boolean(state[field]), fieldIndex < index);
    }
    if (index <= 5) assert(!state.implementation?.head);
    if (index >= 8) equal(state.receipt, original.receipt);
  }
  equal(original, snapshot);
  // Plan numbers never rewind: evidence for an abandoned version cannot authorize a new plan.
  const replanned = transition(
    rollbackState(original, "plan", id),
    "plan",
    plan,
  );
  equal(replanned.plan?.version, 2);
  rejects(
    () =>
      transition(replanned, "approve", {
        planVersion: 1,
        request: "Implement",
      }),
    "current plan",
  );
});

const adoption = {
  request: "Adopt this work and review it",
  worktree: "/tmp/issue-85",
  branch: "issue-85",
  commit: head,
  plan,
};
function adopted(): LifecycleState {
  return transition(createState(issue, "/tmp/issue-85"), "adopt", adoption);
}

Deno.test("adopt records existing work and its skipped stages without inventing a plan review", () => {
  const state = adopted();
  equal(state.phase, "implementing");
  equal(state.plan, { ...plan, version: 1 });
  equal(state.planReview, undefined);
  equal(state.approval, { planVersion: 1, request: adoption.request });
  equal(state.implementation, {
    worktree: "/tmp/issue-85",
    branch: "issue-85",
    head,
  });
  equal(state.adoption, {
    request: adoption.request,
    worktree: "/tmp/issue-85",
    branch: "issue-85",
    commit: head,
    planVersion: 1,
    skipped: [...ADOPTION_SKIPS],
  });
  assert(!state.codeReview && !state.uxReview && !state.verification);
  assert(!("adoption" in implementing()), "other lifecycles keep their digest");
  const focused = transition(
    createState(issue, "/tmp/issue-85"),
    "adopt",
    { ...adoption, focusedChecks: true },
  );
  equal(focused.approval?.focusedChecks, true);
});

Deno.test("adopt refuses other worktrees, planned issues and merge without real reviews", () => {
  const fresh = createState(issue, "/tmp/issue-85");
  rejects(
    () => transition(fresh, "adopt", { ...adoption, worktree: "/tmp/other" }),
    "recorded worker worktree",
  );
  rejects(
    () =>
      transition(
        { ...planned(), workerWorktree: "/tmp/issue-85" },
        "adopt",
        adoption,
      ),
    "without a current plan",
  );
  rejects(() => transition(adopted(), "adopt", adoption), "requires planning");
  rejects(
    () => transition(fresh, "adopt", { ...adoption, request: " " }),
    "must not be blank",
  );
  rejects(
    () =>
      transition(adopted(), "ready", { commit: head, mergeRequest: "Merge" }),
    "Merge authorization must match the reviewed commit",
  );
  const technical = transition(adopted(), "review_code", review);
  rejects(
    () => transition(technical, "ready", { commit: head, mergeRequest: "Go" }),
    "Current UX review",
  );
});

Deno.test("adopted work rolls back to any review stage and to the planning stages it skipped", () => {
  const id = "a6da10b0-c980-4b82-b920-640238095f1b";
  let state = withUx(transition(adopted(), "review_code", review));
  state = transition(state, "verify", verification(state));
  state = transition(state, "ready", { commit: head, mergeRequest: "Merge" });
  for (
    const step of [
      "implement",
      "review_code",
      "review_ux",
      "ready",
      "merge",
    ] as const
  ) {
    const back = rollbackState(state, step, id);
    assert(adoptedPlan(back), step);
    // Only steps that keep the technical review keep the reviewed head.
    equal(
      Boolean(back.implementation?.head),
      step !== "implement" && step !== "review_code",
    );
  }
  rejects(
    () => rollbackState(state, "approve", id),
    "missing review_plan evidence",
  );
  // An explicit rollback restores the real stage; the plan is then reviewed.
  const unreviewed = rollbackState(state, "review_plan", id);
  equal(unreviewed.phase, "planning");
  equal(unreviewed.approval, undefined);
  const planReviewed = transition(unreviewed, "review_plan", {
    planVersion: 1,
    findings: [],
  });
  equal(adoptedPlan(planReviewed), undefined);
  const unplanned = rollbackState(state, "plan", id);
  equal(unplanned.plan, undefined);
  // The same worktree can then be adopted again with a corrected record.
  equal(
    adoptedPlan(transition(unplanned, "adopt", adoption))?.planVersion,
    2,
  );
});

Deno.test("changed requirements void an adoption, which can then be recorded again", () => {
  const state = refreshIssue(adopted(), {
    ...issue,
    note: "Changed criteria",
    digest: "e".repeat(64),
  });
  equal(state.phase, "planning");
  equal(adoptedPlan(state), undefined);
  const again = transition(state, "adopt", {
    ...adoption,
    commit: changedHead,
  });
  equal(again.adoption?.planVersion, 2);
  equal(again.implementation?.head, changedHead);
});

Deno.test("automatic outcome names the stages an adoption skipped", () => {
  const { receipt } = done();
  const summary =
    automaticOutcome({ ...adopted(), phase: "merged", receipt }).summary;
  assert(
    summary.includes(
      `Adopted existing work at ${head}; skipped stages: plan, review_plan, implement.`,
    ),
    summary,
  );
  assert(!automaticOutcome({ ...done() }).summary.includes("Adopted"));
});

Deno.test("rollback cannot skip missing prerequisites and permits retrying the initial step", () => {
  const initial = createState(issue);
  const id = "a6da10b0-c980-4b82-b920-640238095f1b";
  equal(rollbackState(initial, "triage", id).phase, "planning");
  equal(rollbackState(initial, "plan", id).phase, "planning");
  for (const step of LifecycleStepSchema.options.slice(2)) {
    rejects(() => rollbackState(initial, step, id), "missing plan evidence");
  }
  equal(rollbackState(ready(), "merge", id).phase, "ready");
  rejects(
    () => rollbackState(ready(), "summarize", id),
    "missing merge evidence",
  );
});

Deno.test("rollback reopens a completed Agenda task idempotently and verifies its description", async () => {
  let completed = true;
  let reopenCount = 0;
  const expected = { ...issue, digest: await digestIssue(issue) };
  const command = (args: string[]) => {
    if (args.includes("reopen")) {
      equal(args.at(-1), String(issue.itemId));
      completed = false;
      reopenCount++;
      return Promise.resolve({});
    }
    return Promise.resolve({
      schema_version: 2,
      item: {
        ...agendaItem(),
        text: issue.text,
        note: issue.note,
        status: completed ? "done" : "pending",
        completed,
      },
    });
  };
  await reopenAgenda(expected, command);
  await reopenAgenda(expected, command);
  equal(reopenCount, 1);
  await rejectsAsync(
    () => reopenAgenda({ ...expected, digest: "f".repeat(64) }, command),
    "description changed",
  );
  equal(reopenCount, 1);
});

Deno.test("plan revision invalidates approval, code review and merge authorization", () => {
  const previous = ready();
  const state = transition(previous, "plan", {
    ...plan,
    summary: "A revised approach",
  });
  equal(state.phase, "planning");
  equal(state.plan?.version, 2);
  assert(
    !state.approval && !state.planReview && !state.codeReview &&
      !state.mergeAuthorization,
  );
  assert(!state.implementation?.head);
  equal(previous.phase, "ready");
  rejects(
    () =>
      transition(state, "approve", { planVersion: 1, request: "Implement it" }),
    "current plan",
  );
  rejects(
    () =>
      transition(state, "approve", { planVersion: 2, request: "Implement it" }),
    "needs a review",
  );
});

Deno.test("approval requires review and resolution of high or critical findings", () => {
  const finding = {
    id: "race",
    severity: "high",
    description: "Concurrent merge can overwrite evidence",
  };
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [finding],
  });
  rejects(
    () =>
      transition(state, "approve", { planVersion: 1, request: "Implement" }),
    "Resolve blocking",
  );
  state = transition(state, "review_plan", {
    planVersion: 1,
    findings: [{
      ...finding,
      resolution: "Serialize merges with a shared lock",
    }],
  });
  // Rolling back approval retains the current review and its supported dispositions.
  equal(
    effectivePlanFindings(rollbackState(state, "approve", crypto.randomUUID())),
    effectivePlanFindings(state),
  );
  equal(
    transition(state, "approve", { planVersion: 1, request: "Implement" })
      .phase,
    "approved",
  );
});

Deno.test("code review covers every plan step once and explains deviations", () => {
  const state = implementing();
  rejects(
    () =>
      transition(state, "review_code", {
        ...review,
        steps: review.steps.slice(0, 1),
      }),
    "every plan step",
  );
  rejects(
    () =>
      transition(state, "review_code", {
        ...review,
        steps: [review.steps[0], review.steps[0]],
      }),
    "every plan step",
  );
  rejects(
    () =>
      transition(state, "review_code", {
        ...review,
        steps: [{ id: "fix", status: "implemented" }, {
          id: "docs",
          status: "deviated",
        }],
      }),
    "justification",
  );
  const accepted = transition(state, "review_code", {
    ...review,
    steps: [{ id: "fix", status: "implemented" }, {
      id: "docs",
      status: "deviated",
      justification: "Existing documentation already specifies this behavior",
    }],
  });
  equal(accepted.codeReview?.steps[1].status, "deviated");
});

function legacy(state: LifecycleState): LifecycleState {
  const copy = structuredClone(state);
  delete copy.plan!.checks;
  return copy;
}

Deno.test("merge authorization binds the reviewed commit and findings require a user decision", () => {
  rejects(
    () =>
      transition(verified(), "ready", {
        commit: changedHead,
        mergeRequest: "Merge",
      }),
    "reviewed commit",
  );
  const finding = withUx(transition(implementing(), "review_code", {
    ...review,
    findings: [{
      id: "broken",
      severity: "critical",
      description: "Data loss",
    }],
  }));
  rejects(
    () =>
      transition(
        transition(finding, "verify", verification(finding)),
        "ready",
        { commit: head, mergeRequest: "Merge" },
      ),
    "obtain the user's decision",
  );
});

Deno.test("new plans require structured checks that cover existing steps", () => {
  const triaged = transition(createState(issue), "triage", {
    classification: "bug",
    summary: "Confirmed reproduction",
  });
  const { checks: _checks, ...withoutChecks } = plan;
  rejects(() => transition(triaged, "plan", withoutChecks), "checks");
  rejects(
    () => transition(triaged, "plan", { ...plan, checks: [] }),
    "checks",
  );
  rejects(
    () =>
      transition(triaged, "plan", {
        ...plan,
        checks: [plan.checks[0], { ...plan.checks[1], id: "crate" }],
      }),
    "Check IDs must be unique",
  );
  rejects(
    () =>
      transition(triaged, "plan", {
        ...plan,
        checks: [{ ...plan.checks[0], covers: ["fix", "missing"] }],
      }),
    "covers unknown plan steps: missing",
  );
  for (const command of [[], [""], ["cargo", "a\0b"]]) {
    rejects(
      () =>
        transition(triaged, "plan", {
          ...plan,
          checks: [{ ...plan.checks[0], command }],
        }),
      "command",
    );
  }
  rejects(
    () =>
      transition(triaged, "plan", {
        ...plan,
        checks: [{ ...plan.checks[0], id: "Bad ID" }],
      }),
    "Check IDs",
  );
});

Deno.test("verification is bound to the reviewed commit, branch, plan and exact checks", () => {
  const state = reviewed();
  rejects(
    () =>
      transition(state, "verify", verification(state, undefined, changedHead)),
    "reviewed commit",
  );
  const branch = verification(state);
  branch.verification.branch = "other-branch";
  rejects(() => transition(state, "verify", branch), "issue branch");
  const version = verification(state);
  version.verification.planVersion = 2;
  rejects(() => transition(state, "verify", version), "current plan version");
  const reordered = verification(state);
  reordered.verification.checks.reverse();
  rejects(() => transition(state, "verify", reordered), "exactly as approved");
  const edited = verification(state);
  edited.verification.checks[0].command = ["/usr/bin/true"];
  rejects(() => transition(state, "verify", edited), "exactly as approved");
  const dropped = verification(state);
  dropped.verification.checks.pop();
  rejects(() => transition(state, "verify", dropped), "exactly as approved");
  const lying = verification(state, [{ exitCode: 1 }, { exitCode: 0 }]);
  lying.verification.status = "passed";
  rejects(() => transition(state, "verify", lying), "exit codes");
  const dirty = verification(state, [
    { exitCode: 0, worktreeUnchanged: false },
    { exitCode: 0 },
  ]);
  dirty.verification.checks[0].status = "passed";
  rejects(() => transition(state, "verify", dirty), "exit codes");
  rejects(
    () => transition(implementing(), "verify", verification(state)),
    "code review",
  );
  rejects(
    () => transition(legacy(state), "verify", verification(state)),
    "legacy plan",
  );
  // An empty list would be neither legacy nor verifiable.
  const empty = structuredClone(state);
  empty.plan!.checks = [];
  rejects(() => transition(empty, "verify", verification(state)), "checks");
});

Deno.test("ready requires a passing verification of the reviewed commit; reviewer checks are advisory", () => {
  const state = reviewed();
  rejects(
    () => transition(state, "ready", { commit: head, mergeRequest: "Merge" }),
    "Run verify",
  );
  const failed = transition(
    state,
    "verify",
    verification(state, [{ exitCode: 0 }, { exitCode: 2 }]),
  );
  equal(failed.verification?.status, "failed");
  rejects(
    () => transition(failed, "ready", { commit: head, mergeRequest: "Merge" }),
    "Verification failed for docs",
  );
  // An explicit rerun at the same commit replaces the failed run.
  const rerun = transition(failed, "verify", verification(failed));
  equal(rerun.verification?.status, "passed");
  equal(
    transition(rerun, "ready", { commit: head, mergeRequest: "Merge" }).phase,
    "ready",
  );
  const advisory = transition(implementing(), "review_code", {
    ...review,
    preliminaryChecks: [{
      command: "cargo x test selected_test",
      result: "failed",
      summary: "Reviewer saw a failure",
    }],
  });
  equal(
    transition(
      transition(withUx(advisory), "verify", verification(advisory)),
      "ready",
      { commit: head, mergeRequest: "Merge" },
    ).phase,
    "ready",
  );
});

Deno.test("mergeGate is the single ready/verified rule", () => {
  const state = reviewed();
  const gate = (value: LifecycleState) =>
    mergeGate(value.plan!, value.codeReview!, value.verification);
  equal(gate(state), { kind: "unverified" });
  const passed = verified();
  equal(gate(passed).kind, "passed");
  const failed = transition(
    state,
    "verify",
    verification(state, [{ exitCode: 0 }, { exitCode: 2 }]),
  );
  equal(gate(failed).kind, "failed");
  // A verification of another commit or plan version is not current evidence.
  for (
    const stale of [
      { ...passed.verification!, commit: changedHead },
      { ...passed.verification!, planVersion: 2 },
    ]
  ) {
    equal(
      mergeGate(passed.plan!, passed.codeReview!, stale),
      { kind: "unverified" },
    );
  }
  equal(gate(legacy(passed)), { kind: "legacy", failedPreliminary: false });
  equal(
    mergeGate(legacy(passed).plan!, {
      ...passed.codeReview!,
      preliminaryChecks: [{
        command: "cargo x test selected_test",
        result: "failed",
        summary: "Behavior regression",
      }],
    }, undefined),
    { kind: "legacy", failedPreliminary: true },
  );
});

Deno.test("a timed-out check result has no exit code and cannot pass", () => {
  const { verification: record } = verification(reviewed(), [
    { exitCode: null },
    { exitCode: 0 },
  ]);
  const timedOut = structuredClone(record);
  Object.assign(timedOut.checks[0], { timedOut: true });
  assert(VerificationSchema.safeParse(timedOut).success);
  const withExit = structuredClone(timedOut);
  Object.assign(withExit.checks[0], { exitCode: 0 });
  assert(!VerificationSchema.safeParse(withExit).success);
});

Deno.test("legacy plans without checks keep the reviewer-reported gate", () => {
  const state = legacy(reviewed());
  equal(
    transition(state, "ready", { commit: head, mergeRequest: "Merge" }).phase,
    "ready",
  );
  const failed = legacy(withUx(transition(implementing(), "review_code", {
    ...review,
    preliminaryChecks: [{
      command: "cargo x test selected_test",
      result: "failed",
      summary: "Behavior regression",
    }],
  })));
  rejects(
    () => transition(failed, "ready", { commit: head, mergeRequest: "Merge" }),
    "failed preliminary",
  );
});

Deno.test("verification goes stale after repair, a new review, a new plan, refresh or rollback", () => {
  const state = verified();
  const stale = [
    transition(state, "repair", { reason: "Fix a flaky check" }),
    transition(state, "review_code", { ...review, commit: changedHead }),
    transition(state, "plan", plan),
    transition(state, "implement", {
      worktree: "/tmp/issue-85",
      branch: "issue-85",
    }),
    refreshIssue(state, { ...issue, note: "Changed", digest: "d".repeat(64) }),
    rollbackState(state, "review_code", "a6da10b0-c980-4b82-b920-640238095f1c"),
    rollbackState(state, "implement", "a6da10b0-c980-4b82-b920-640238095f1d"),
  ];
  for (const next of stale) {
    assert(!next.verification, JSON.stringify(next));
    rejects(
      () => transition(next, "ready", { commit: head, mergeRequest: "Merge" }),
      "",
    );
  }
  // Rolling back only the merge decision keeps verification of the same commit.
  const authorized = transition(state, "ready", {
    commit: head,
    mergeRequest: "Merge",
  });
  equal(
    rollbackState(authorized, "ready", "a6da10b0-c980-4b82-b920-640238095f1e")
      .verification,
    state.verification,
  );
});

const mainHead = "e".repeat(40);
/** A verification with baseline results and a rebase probe; the status follows all three. */
function extendedVerification(
  state: LifecycleState,
  baseline: { id: string; exitCode: number | null }[],
  probe?: Record<string, unknown>,
  plan: { exitCode: number | null }[] = [{ exitCode: 0 }, { exitCode: 0 }],
) {
  const input = verification(state, plan);
  const record: Record<string, unknown> = { ...input.verification };
  const results = baseline.map(({ id, exitCode }) => ({
    id,
    command: ["cargo", "x", id],
    exitCode,
    durationMs: 900,
    log: `baseline-log-${input.verification.id}-${id}`,
    worktreeUnchanged: true,
    status: exitCode === 0 ? "passed" : "failed",
  }));
  if (results.length) record.baseline = results;
  if (probe) record.rebaseProbe = probe;
  record.status = input.verification.status === "passed" &&
      results.every((r) => r.status === "passed") &&
      probe?.status !== "conflicts"
    ? "passed"
    : "failed";
  return { verification: record };
}

Deno.test("verification records baseline checks and the rebase probe separately from plan checks", () => {
  const state = reviewed();
  // A record from before baseline checks and the probe keeps its meaning.
  const old = verification(state);
  assert(VerificationSchema.safeParse(old.verification).success);
  equal(transition(state, "verify", old).verification?.baseline, undefined);
  const input = extendedVerification(
    state,
    [{ id: "format", exitCode: 0 }, { id: "lint", exitCode: 0 }],
    { main: mainHead, status: "clean" },
  );
  const next = transition(state, "verify", input);
  equal(next.verification?.status, "passed");
  equal(next.verification?.checks.map((check) => check.id), ["crate", "docs"]);
  equal(next.verification?.baseline?.map((check) => check.id), [
    "format",
    "lint",
  ]);
  equal(next.verification?.rebaseProbe, { main: mainHead, status: "clean" });
  equal(
    transition(next, "ready", { commit: head, mergeRequest: "Merge" }).phase,
    "ready",
  );
  // An empty baseline list is not recorded; the field is absent instead.
  rejects(
    () =>
      transition(state, "verify", {
        verification: { ...old.verification, baseline: [] },
      }),
    "",
  );
  // A baseline result carries no plan coverage.
  const covered = structuredClone(input);
  (covered.verification.baseline as Record<string, unknown>[])[0].covers = [
    "fix",
  ];
  rejects(() => transition(state, "verify", covered), "");
});

Deno.test("verification status follows baseline results and rebase conflicts", () => {
  const state = reviewed();
  const failedBaseline = extendedVerification(state, [
    { id: "lint", exitCode: 101 },
  ]);
  equal(failedBaseline.verification.status, "failed");
  equal(
    transition(state, "verify", failedBaseline).verification?.status,
    "failed",
  );
  const lyingBaseline = structuredClone(failedBaseline);
  lyingBaseline.verification.status = "passed";
  rejects(() => transition(state, "verify", lyingBaseline), "exit codes");
  const lyingResult = structuredClone(failedBaseline);
  (lyingResult.verification.baseline as Record<string, unknown>[])[0].status =
    "passed";
  rejects(() => transition(state, "verify", lyingResult), "exit codes");
  const conflicts = extendedVerification(state, [], {
    main: mainHead,
    status: "conflicts",
    paths: ["src/lib.rs"],
  });
  equal(conflicts.verification.status, "failed");
  transition(state, "verify", conflicts);
  const lyingConflicts = structuredClone(conflicts);
  lyingConflicts.verification.status = "passed";
  rejects(() => transition(state, "verify", lyingConflicts), "exit codes");
  // An unavailable probe is not a failure.
  const unavailable = extendedVerification(state, [], {
    status: "unavailable",
    reason: "git merge-tree --write-tree failed",
  });
  equal(unavailable.verification.status, "passed");
  equal(
    transition(state, "verify", unavailable).verification?.status,
    "passed",
  );
  const duplicate = extendedVerification(state, [
    { id: "lint", exitCode: 0 },
    { id: "lint", exitCode: 0 },
  ]);
  rejects(
    () => transition(state, "verify", duplicate),
    "Baseline check IDs must be unique",
  );
});

Deno.test("RebaseProbeSchema enforces status-specific fields", () => {
  const valid = [
    { main: mainHead, status: "clean" },
    { main: mainHead, status: "conflicts", paths: ["a"] },
    { main: mainHead, status: "conflicts", paths: ["a"], pathsTruncated: 3 },
    { status: "unavailable", reason: "local main is not a commit" },
    { main: mainHead, status: "unavailable", reason: "merge-tree failed" },
  ];
  for (const probe of valid) {
    assert(RebaseProbeSchema.safeParse(probe).success, JSON.stringify(probe));
  }
  const invalid = [
    { status: "clean" },
    { status: "conflicts", paths: ["a"] },
    { main: mainHead, status: "conflicts" },
    { main: mainHead, status: "clean", paths: [] },
    { main: mainHead, status: "clean", reason: "why" },
    { status: "unavailable" },
    { main: mainHead, status: "clean", pathsTruncated: 1 },
    { main: mainHead, status: "conflicts", paths: ["a"], pathsTruncated: 0 },
    { main: "main", status: "clean" },
    { main: mainHead, status: "clean", extra: true },
  ];
  for (const probe of invalid) {
    assert(!RebaseProbeSchema.safeParse(probe).success, JSON.stringify(probe));
  }
});

Deno.test("ready names failed baseline checks and rebase conflicts", () => {
  const state = reviewed();
  const failed = transition(
    state,
    "verify",
    extendedVerification(
      state,
      [{ id: "format", exitCode: 0 }, { id: "lint", exitCode: 101 }],
      { main: mainHead, status: "conflicts", paths: ["src/lib.rs"] },
      [{ exitCode: 0 }, { exitCode: 2 }],
    ),
  );
  rejects(
    () => transition(failed, "ready", { commit: head, mergeRequest: "Merge" }),
    "Verification failed for rebase-probe, baseline:lint, docs;",
  );
});

Deno.test("verification failure items list conflicts, baseline and plan failures", () => {
  const state = reviewed();
  const paths = Array.from({ length: 22 }, (_, i) => `file-${i}.rs`);
  const failed = transition(
    state,
    "verify",
    extendedVerification(
      state,
      [{ id: "lint", exitCode: 101 }],
      {
        main: mainHead,
        status: "conflicts",
        paths,
        pathsTruncated: 5,
      },
      [{ exitCode: 0 }, { exitCode: 2 }],
    ),
  ).verification!;
  const id = failed.id;
  equal(verificationFailureItems(failed), [
    `rebase conflicts with local main ${mainHead} in ${
      paths.slice(0, 20).join(", ")
    } (+7 more)`,
    `baseline lint (exit 101; log: baseline-log-${id}-lint)`,
    `docs (exit 2; log: check-log-${id}-docs)`,
  ]);
  equal(
    verificationFailureItems(failed, (log) => `query ${log}`)[2],
    `docs (exit 2; log: query check-log-${id}-docs)`,
  );
  failed.checks[1].bootstrapLog = "/control/docs.log";
  equal(
    verificationFailureItems(failed, (log) => `query ${log}`)[2],
    "docs (exit 2; log: /control/docs.log)",
  );
  equal(
    verificationFailureItems(failed)[2],
    `docs (exit 2; log: check-log-${id}-docs)`,
  );
  assert(
    describeVerificationFailure(failed).startsWith(
      `Verification ${id} failed at ${head} (plan version 1): rebase conflicts`,
    ),
  );
});

Deno.test("repair attaches a failed verification and needs no reason", () => {
  const state = reviewed();
  const failed = transition(
    state,
    "verify",
    extendedVerification(
      state,
      [{ id: "lint", exitCode: 101 }],
      { main: mainHead, status: "conflicts", paths: ["src/lib.rs", "a b.rs"] },
    ),
  );
  const id = failed.verification!.id;
  const repaired = transition(failed, "repair", {});
  equal(repaired.phase, "implementing");
  assert(!repaired.verification && !repaired.codeReview);
  const description = describeVerificationFailure(failed.verification!);
  equal(repaired.lastFailure, description);
  assert(
    repaired.lastFailure!.startsWith(`Verification ${id} failed at ${head}`),
  );
  assert(
    repaired.lastFailure!.includes(
      `baseline lint (exit 101; log: baseline-log-${id}-lint)`,
    ),
    repaired.lastFailure,
  );
  assert(repaired.lastFailure!.includes("src/lib.rs, a b.rs"));
  equal(
    transition(failed, "repair", { reason: "The lint is a real defect" })
      .lastFailure,
    `The lint is a real defect\n\n${description}`,
  );
});

Deno.test("repair without a recorded failure still requires a reason", () => {
  for (const state of [implementing(), reviewed(), verified(), ready()]) {
    rejects(
      () => transition(state, "repair", {}),
      "repair needs a reason unless a failed verification or merge attempt is recorded",
    );
    equal(
      transition(state, "repair", { reason: "Rework it" }).lastFailure,
      "Rework it",
    );
  }
  rejects(() => transition(reviewed(), "repair", { reason: " " }), "");
});

Deno.test("repair attaches a merge failure without a reason", () => {
  const attempt = {
    id: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalHead: head,
    startedAt: "2026-11-03T12:00:00Z",
  };
  const failed = recordMergeFailure(
    transition(ready(), "begin_merge", { attempt }),
    {
      attemptId: attempt.id,
      at: "2026-11-03T12:30:00.000Z",
      originalCommit: head,
      summary: "phases failed: lint; exit 101",
      failure: "cargo x ci check failed: phases failed: lint",
      ciStatus: "failed",
      logResource: `merge-log-${attempt.id}`,
      exitCode: 101,
      phases: [{ name: "lint", status: "failed" as const }],
      failedTests: [],
    },
  );
  equal(
    transition(failed, "repair", {}).lastFailure,
    `Merge attempt ${attempt.id} failed: phases failed: lint; exit 101`,
  );
});

Deno.test("Agenda description change invalidates decisions but preserves plan numbering and worktree", () => {
  const state = refreshIssue(ready(), {
    ...issue,
    note: "Changed acceptance criteria",
    digest: "d".repeat(64),
  });
  equal(state.phase, "planning");
  equal(state.implementation?.worktree, "/tmp/issue-85");
  assert(
    !state.plan && !state.classification && !state.approval &&
      !state.codeReview && !state.mergeAuthorization,
  );
  const next = transition(state, "plan", plan);
  equal(next.classification, undefined);
  equal(next.plan?.version, 2);
  rejects(
    () => refreshIssue(state, { ...issue, itemId: 86 }),
    "different Agenda identity",
  );
});

Deno.test("merge receipt requires matching attempt, reviewed commit and explicit CI skip request", () => {
  const attempt = {
    id: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalHead: head,
    startedAt: "2026-11-03T12:00:00Z",
  };
  const state = transition(ready(), "begin_merge", { attempt });
  rejects(
    () =>
      transition(ready(), "begin_merge", {
        attempt: { ...attempt, id: "not-a-uuid" },
      }),
    "UUID",
  );
  rejects(
    () =>
      transition(implementing(), "review_code", {
        ...review,
        commit: "a".repeat(41),
      }),
    "Invalid string",
  );
  const receipt = {
    attemptId: attempt.id,
    originalCommit: head,
    rebasedCommit: changedHead,
    baseCommit: "e".repeat(40),
    mergedCommit: changedHead,
    worktree: "/tmp/issue-85",
    branch: "issue-85",
    ciStatus: "passed",
    mergedAt: "2026-11-03T13:00:00Z",
  };
  rejects(
    () => transition(ready(), "merged", { receipt }),
    "active authorized attempt",
  );
  rejects(
    () =>
      transition(state, "merged", {
        receipt: { ...receipt, originalCommit: changedHead },
      }),
    "active authorized attempt",
  );
  rejects(
    () =>
      transition(state, "merged", {
        receipt: { ...receipt, ciStatus: "skipped" },
      }),
    "explicit request",
  );
  rejects(
    () =>
      transition(state, "merged", {
        receipt: { ...receipt, mergedCommit: head },
      }),
    "verified rebased commit",
  );
  rejects(
    () =>
      transition(state, "merged", {
        receipt: { ...receipt, skipCiRequest: "Skip CI" },
      }),
    "cannot also claim",
  );
  const skipCiRequest = "Skip CI for this merge";
  const skipped = transition(ready(), "begin_merge", {
    attempt: { ...attempt, skipCiRequest },
  });
  equal(
    transition(skipped, "merged", {
      receipt: { ...receipt, ciStatus: "skipped", skipCiRequest },
    }).phase,
    "merged",
  );
  rejects(() => transition(state, "plan", plan), "active merge attempt");
  const merged = transition(state, "merged", { receipt });
  equal(merged.phase, "merged");
  rejects(
    () =>
      transition(merged, "done", {
        summary: "Still broken",
        outcomeMet: false,
      }),
    "true",
  );
  equal(
    transition(merged, "done", {
      summary: "Acceptance criteria verified",
      outcomeMet: true,
    }).phase,
    "done",
  );
  rejects(
    () => transition(merged, "repair", { reason: "Undo it" }),
    "requires",
  );
  rejects(
    () => refreshIssue(merged, { ...issue, digest: "f".repeat(64) }),
    "requires",
  );
});

Deno.test("repair retains approved plan but requires fresh code review and merge authorization", () => {
  const state = transition(ready(), "begin_merge", {
    attempt: {
      id: "a6da10b0-c980-4b82-b920-640238095f1a",
      originalHead: head,
      skipCiRequest: "Skip CI for this merge",
      startedAt: "2026-11-03T12:00:00Z",
    },
  });
  const repaired = transition(state, "repair", {
    reason: "CI failed after rebase",
  });
  equal(repaired.phase, "implementing");
  assert(repaired.plan && repaired.approval);
  assert(
    !repaired.attempt && !repaired.codeReview && !repaired.mergeAuthorization,
  );
  rejects(
    () =>
      transition(repaired, "ready", { commit: head, mergeRequest: "Merge" }),
    "reviewed commit",
  );
});

Deno.test("a failed merge attempt is recorded once and survives repair, a later merge and rollback", () => {
  const attempt = {
    id: "a6da10b0-c980-4b82-b920-640238095f1a",
    originalHead: head,
    startedAt: "2026-11-03T12:00:00Z",
  };
  const started = transition(ready(), "begin_merge", { attempt });
  const failure = {
    attemptId: attempt.id,
    at: "2026-11-03T12:30:00.000Z",
    originalCommit: head,
    summary: "phases failed: test; tests: demo tests::flaky; exit 101",
    failure: "cargo x ci check failed: phases failed: test",
    ciStatus: "failed",
    log: "/repo/.git/yinz-lifecycle/merges/a6da/ci-check.log",
    logResource: `merge-log-${attempt.id}`,
    exitCode: 101,
    phases: [{ name: "test", status: "failed" as const }],
    failedTests: ["demo tests::flaky"],
  };
  rejects(
    () => recordMergeFailure(ready(), failure),
    "active attempt",
  );
  rejects(
    () =>
      recordMergeFailure(started, { ...failure, originalCommit: changedHead }),
    "active attempt",
  );
  const failed = recordMergeFailure(started, failure);
  equal(failed.mergeFailures, [failure]);
  equal(
    failed.lastFailure,
    `Merge attempt ${attempt.id} failed: ${failure.summary}; log: ${failure.log}`,
  );
  // A retry of the failed attempt keeps the original evidence.
  const retried = recordMergeFailure(
    { ...failed, lastFailure: "This attempt failed; create a new attempt" },
    { ...failure, summary: "This attempt failed" },
  );
  equal(retried.mergeFailures, [failure]);
  rejects(() => transition(failed, "plan", plan), "active merge attempt");
  const repaired = transition(failed, "repair", { reason: "Fix the flake" });
  equal(repaired.mergeFailures, [failure]);
  equal(
    repaired.lastFailure,
    `Fix the flake\n\nMerge attempt ${attempt.id} failed: ${failure.summary}; log: ${failure.log}`,
  );
  assert(!repaired.attempt);
  const second = transition(ready(), "begin_merge", {
    attempt: { ...attempt, id: "b6da10b0-c980-4b82-b920-640238095f1a" },
  });
  const merged = transition(
    { ...second, mergeFailures: repaired.mergeFailures },
    "merged",
    {
      receipt: {
        attemptId: "b6da10b0-c980-4b82-b920-640238095f1a",
        originalCommit: head,
        rebasedCommit: changedHead,
        baseCommit: "e".repeat(40),
        mergedCommit: changedHead,
        worktree: "/tmp/issue-85",
        branch: "issue-85",
        ciStatus: "passed",
        mergedAt: "2026-11-03T13:00:00Z",
        previousAttempts: [{
          attemptId: attempt.id,
          summary: failure.summary,
          log: failure.log,
        }],
      },
    },
  );
  equal(merged.mergeFailures, [failure]);
  equal(merged.receipt?.previousAttempts?.[0].attemptId, attempt.id);
  equal(rollbackState(merged, "implement", crypto.randomUUID()).mergeFailures, [
    failure,
  ]);
});

Deno.test("issue digest includes exact description and identity in deterministic key order", async () => {
  const digest = await digestIssue(issue);
  equal(
    digest,
    await digestIssue({
      note: issue.note,
      text: issue.text,
      itemId: issue.itemId,
      workspace: issue.workspace,
    }),
  );
  assert(digest !== await digestIssue({ ...issue, note: issue.note + "\n" }));
  assert(digest !== await digestIssue({ ...issue, workspace: "other" }));
  assert(digest !== await digestIssue({ ...issue, itemId: 86 }));
});

function agendaItem() {
  return {
    id: 85,
    kind: "task",
    text: "Fix issue",
    note: "Acceptance criteria",
    status: "pending",
    completed: false,
    blocked: false,
    discarded_at: null,
    assignments: [],
  };
}

Deno.test("Agenda reads use required fields across schema versions", async () => {
  const expected = { ...issue, digest: await digestIssue(issue) };
  const assignments = [
    { value: "standard", category: 1, source_details: { inherited: true } },
    { value: { text: { display: "label" }, metadata: [] } },
    { value: { number: null } },
    {
      value: {
        date: { recurrence: null, temporal: { kind: "future", timezone: {} } },
        metadata: {},
      },
    },
    { value: { date: { recurrence: null } } },
  ];
  for (
    const envelope of [{ schema_version: 1 }, { schema_version: 2 }, {
      schema_version: 99,
    }, {}]
  ) {
    for (const status of ["pending", "in-progress", "waiting", "done"]) {
      const completed = status === "done";
      equal(
        await readAgenda("default", 85, completed, (args) => {
          equal(args, [
            "--workspace",
            "default",
            "--json",
            "item",
            "show",
            "85",
          ]);
          return Promise.resolve({
            ...envelope,
            item: {
              ...agendaItem(),
              status,
              completed,
              assignments,
              relationships: { prerequisites: [] },
            },
            extra: true,
          });
        }),
        expected,
      );
    }
  }
});

Deno.test("Agenda reads reject missing fields and ineligible issue records", async () => {
  for (const field of Object.keys(agendaItem())) {
    const item = Object.fromEntries(
      Object.entries(agendaItem()).filter(([key]) => key !== field),
    );
    await rejectsAsync(
      () => readAgenda("default", 85, false, () => Promise.resolve({ item })),
      field,
    );
  }
  const cases: [Record<string, unknown>, string][] = [
    [{ kind: "note" }, "reference notes"],
    [{ text: "" }, "text"],
    [{ note: [] }, "note"],
    [{ discarded_at: 1 }, "trashed"],
    [{ discarded_at: "yesterday" }, "discarded_at"],
    [{ completed: true, status: "done" }, "completed"],
    [{ completed: "false" }, "completed"],
    [{ status: "cancelled" }, "cancelled"],
    [{ status: null }, "status"],
    [{ status: "done" }, "completion state"],
    [{ status: "pending", completed: true }, "completion state"],
    [{ status: "unknown" }, "status"],
    [{ blocked: true }, "prerequisites"],
    [{ blocked: 0 }, "blocked"],
    [{ id: 86 }, "different item ID"],
    [{ id: "85" }, "id"],
    [{ assignments: {} }, "assignments"],
    [{ assignments: [null] }, "assignments"],
    [{ assignments: [{}] }, "value"],
    [{ assignments: [{ value: [] }] }, "value"],
    [{ assignments: [{ value: {} }] }, "assignment value"],
    [{ assignments: [{ value: { date: null, text: "" } }] }, "object"],
    [{ assignments: [{ value: { date: {} } }] }, "recurrence"],
    [{
      assignments: [{
        value: { date: { recurrence: { frequency: "daily" } }, text: "" },
      }],
    }, "Recurring"],
    [{
      assignments: [{ value: { date: { recurrence: false } } }],
    }, "Recurring"],
  ];
  for (const [patch, message] of cases) {
    await rejectsAsync(
      () =>
        readAgenda(
          "default",
          85,
          false,
          () =>
            Promise.resolve({
              schema_version: 2,
              item: { ...agendaItem(), ...patch },
            }),
        ),
      message,
    );
  }
  await rejectsAsync(
    () =>
      readAgenda("default", 85, true, () =>
        Promise.resolve({
          item: { ...agendaItem(), status: "cancelled" },
        })),
    "cancelled",
  );
});

Deno.test("blocked Agenda diagnostics share one deadline for prerequisites and children", async () => {
  for (const stall of ["prerequisites:85", "children:85"]) {
    const lookups: string[] = [];
    const signals: (AbortSignal | undefined)[] = [];
    await rejectsAsync(
      () =>
        readAgenda("default", 85, false, (args, signal) => {
          if (args[4] === "show") {
            return Promise.resolve({
              item: { ...agendaItem(), blocked: true },
            });
          }
          const relation = args.at(-1)!;
          lookups.push(relation);
          signals.push(signal);
          if (relation !== stall) {
            return Promise.resolve({ items: [agendaItem()] });
          }
          if (!signal) throw new Error("missing deadline");
          return new Promise((_resolve, reject) =>
            signal.addEventListener("abort", () => reject(signal.reason), {
              once: true,
            })
          );
        }),
      stall === "children:85"
        ? "prerequisites: #85"
        : "blocked by unfinished prerequisites",
    );
    equal(
      lookups,
      stall === "children:85" ? ["prerequisites:85", stall] : [stall],
    );
    assert(
      signals[0]?.aborted && signals.every((signal) => signal === signals[0]),
    );
  }
});

Deno.test("Agenda status sync preserves terminal, trashed and matching tasks and checks the receipt", async () => {
  for (
    const patch of [
      { status: "done", completed: true },
      { status: "cancelled" },
      { discarded_at: 1 },
      { kind: "note", status: null },
      { status: "waiting" },
    ]
  ) {
    await setAgendaWorkStatus("default", 85, "waiting", (args) => {
      equal(args.slice(3), ["item", "show", "85"]);
      return Promise.resolve({ item: { ...agendaItem(), ...patch } });
    });
  }
  for (
    const patch of [{ id: 3 }, { status: "in-progress" }, { completed: true }]
  ) {
    await rejectsAsync(
      () =>
        setAgendaWorkStatus("default", 85, "waiting", (args) =>
          Promise.resolve(
            args[4] === "show"
              ? { item: agendaItem() }
              : { items: [{ ...agendaItem(), status: "waiting", ...patch }] },
          )),
      "did not confirm",
    );
  }
});

Deno.test("Agenda completion requires a single matching done confirmation and no successor", async () => {
  const captured = { ...issue, digest: await digestIssue(issue) };
  const confirmed = { id: 85, status: "done", completed: true };
  const cases: [Record<string, unknown>, string][] = [
    [{ items: [] }, "items"],
    [{ items: [confirmed, confirmed] }, "items"],
    [{ items: [{ ...confirmed, id: 86 }] }, "confirm issue completion"],
    [{ items: [{ status: "done", completed: true }] }, "id"],
    [{ items: [{ ...confirmed, status: "pending" }] }, "status"],
    [{ items: [{ ...confirmed, completed: false }] }, "completed"],
    [{ items: [{ id: 85, status: "done" }] }, "completed"],
    [{ completion: {} }, "created_items"],
    [{ completion: { created_items: {} } }, "created_items"],
    [{ completion: { created_items: [{ id: 86 }] } }, "created_items"],
    [{ completion: { created: 1, created_items: [] } }, "created"],
  ];
  for (const [patch, message] of cases) {
    const methods: string[] = [];
    await rejectsAsync(() =>
      completeAgenda(captured, (args) => {
        const method = args[4];
        methods.push(method);
        return Promise.resolve(
          method === "show" ? { item: agendaItem() } : {
            items: [confirmed],
            completion: { created_items: [] },
            ...patch,
          },
        );
      }), message);
    equal(methods, ["show", "done"]);
  }
});

Deno.test("Agenda completion is idempotent, checks the description, and never rewrites it", async () => {
  const captured = { ...issue, digest: await digestIssue(issue) };
  let completed = false;
  const calls: string[][] = [];
  const command = (args: string[]): Promise<unknown> => {
    calls.push(args);
    const item = {
      ...agendaItem(),
      status: completed ? "done" : "pending",
      completed,
    };
    if (args[4] === "done") {
      completed = true;
      return Promise.resolve({
        items: [{ id: 85, status: "done", completed }],
        completion: { created_items: [] },
      });
    }
    return Promise.resolve({ schema_version: 2, item });
  };
  equal(await completeAgenda(captured, command), captured);
  equal(await completeAgenda(captured, command), captured);
  equal(
    calls,
    ["show", "done", "show", "show", "done", "show"].map((method) => [
      "--workspace",
      "default",
      "--json",
      "item",
      method,
      "85",
    ]),
  );
  let writes = 0;
  await rejectsAsync(() =>
    completeAgenda(captured, (args) => {
      if (args[4] === "done") writes += 1;
      return Promise.resolve({
        schema_version: 1,
        item: { ...agendaItem(), note: "New requirements" },
      });
    }), "description changed");
  equal(writes, 0);
});

Deno.test("Agenda completion rechecks eligibility and requirements after confirmation", async () => {
  const captured = { ...issue, digest: await digestIssue(issue) };
  const cases: [Record<string, unknown>, string][] = [
    [{ status: "pending", completed: false }, "still pending"],
    [{ note: "New requirements" }, "description changed during completion"],
    [{ blocked: true }, "prerequisites"],
    [{ assignments: undefined }, "assignments"],
  ];
  for (const [patch, message] of cases) {
    let doneCalled = false;
    await rejectsAsync(() =>
      completeAgenda(captured, (args) => {
        if (args[4] === "done") {
          doneCalled = true;
          return Promise.resolve({
            schema_version: 2,
            items: [{ id: 85, status: "done", completed: true }],
            completion: { created_items: [], created: 0, completed: 1 },
          });
        }
        return Promise.resolve({
          item: doneCalled
            ? { ...agendaItem(), status: "done", completed: true, ...patch }
            : agendaItem(),
        });
      }), message);
    assert(doneCalled);
  }
});

Deno.test("adjudications preserve the review, gate by effective severity and reject stale or invalid dispositions", () => {
  const findings = ["resolved", "rejected", "downgraded"].map((id) => ({
    id,
    severity: "high",
    description: id,
    requirement: "Correct caller behavior",
    mechanism: "Caller bypasses validation",
    evidence: ["src/lib.rs:42"],
  }));
  const original = transition(planned(), "review_plan", {
    planVersion: 1,
    findings,
  });
  const input = {
    planVersion: 1,
    reviewFingerprint: reviewFingerprint(original),
    dispositions: findings.map((f) => ({
      findingId: f.id,
      disposition: f.id,
      rationale: "Inspected the guarded caller",
      evidence: ["src/caller.rs:20 checks the input"],
      ...(f.id === "downgraded" ? { severity: "low" } : {}),
    })),
  };
  const state = transition(original, "adjudicate_plan", input);
  equal(state.planReview, original.planReview);
  equal(
    effectivePlanFindings(state).map((f) =>
      !!f.resolution || f.severity === "low"
    ),
    [true, true, true],
  );
  equal(
    transition(state, "approve", { planVersion: 1, request: "Implement" })
      .phase,
    "approved",
  );
  rejects(
    () =>
      transition(original, "approve", { planVersion: 1, request: "Implement" }),
    "Resolve blocking",
  );
  for (
    const stale of [
      transition(original, "plan", plan),
      transition(original, "review_plan", { planVersion: 1, findings: [] }),
      rollbackState(original, "review_plan", crypto.randomUUID()),
    ]
  ) {
    rejects(() => transition(stale, "adjudicate_plan", input), "current");
    assert(effectivePlanFindings(stale).every((f) => !f.resolution));
  }
  rejects(() =>
    transition(original, "adjudicate_plan", {
      ...input,
      dispositions: [{ ...input.dispositions[0], findingId: "unknown" }],
    }), "Unknown finding");
  rejects(() =>
    transition(original, "adjudicate_plan", {
      ...input,
      dispositions: [{ ...input.dispositions[2], severity: "critical" }],
    }), "lower");
  rejects(() =>
    transition(original, "adjudicate_plan", {
      ...input,
      dispositions: [{ ...input.dispositions[0], evidence: [] }],
    }), "Too small");
  rejects(() =>
    transition(original, "adjudicate_plan", {
      ...input,
      dispositions: [{ ...input.dispositions[0], disposition: "accepted" }],
    }), "Invalid option");
});

Deno.test("reopening an adjudicated or fixed concern requires new evidence addressing its disposition", () => {
  const finding = {
    id: "caller",
    severity: "high" as const,
    description: "Caller gap",
    requirement: "Validate input",
    mechanism: "Caller bypasses the guard",
    evidence: ["src/lib.rs:42"],
  };
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [finding],
  });
  state = transition(state, "adjudicate_plan", {
    planVersion: 1,
    reviewFingerprint: reviewFingerprint(state),
    dispositions: [{
      findingId: "caller",
      disposition: "rejected",
      rationale: "Guard exists",
      evidence: ["src/caller.rs:20"],
    }],
  });
  const review = { planVersion: 1, findings: [finding] };
  rejects(() => validatePlanReview(state, review), "Reopening caller");
  state = transition(state, "plan", plan);
  equal(
    state.planningContext?.history.findLast((h) => h.adjudications.length)
      ?.adjudications[0].dispositions[0].disposition,
    "rejected",
  );
  rejects(
    () => validatePlanReview(state, { ...review, planVersion: 2 }),
    "Reopening caller",
  );
  rejects(
    () =>
      validatePlanReview(state, {
        planVersion: 2,
        findings: [{
          ...finding,
          reopening: { rationale: "Still broken", evidence: ["src/lib.rs:42"] },
        }],
      }),
    "new evidence",
  );
  validatePlanReview(state, {
    planVersion: 2,
    findings: [{
      ...finding,
      reopening: {
        rationale: "The guard excludes the remote caller",
        evidence: ["src/remote.rs:81"],
      },
    }],
  });
  const fixed = transition(
    transition(transition(planned(), "review_plan", review), "plan", plan),
    "review_plan",
    { planVersion: 2, findings: [] },
  );
  rejects(
    () => validatePlanReview(fixed, { ...review, planVersion: 2 }),
    "Reopening caller",
  );
});

Deno.test("refresh alone renews the allowance and history never becomes current review evidence", () => {
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [],
  });
  state = transition(state, "plan", plan);
  assert(state.planningContext?.automaticRevisionConsumed);
  state = rollbackState(state, "plan", crypto.randomUUID());
  assert(state.planningContext?.automaticRevisionConsumed);
  const unchanged = refreshIssue(state, issue);
  assert(unchanged.planningContext?.automaticRevisionConsumed);
  state = refreshIssue(state, {
    ...issue,
    note: "New requirement",
    digest: "e".repeat(64),
  });
  equal(state.planningContext?.generation, 1);
  equal(state.planningContext?.automaticRevisionConsumed, false);
  equal(state.planReview, undefined);
  assert(state.planningContext!.history.length > 0);
  state = transition(state, "triage", {
    classification: "feature",
    summary: "Investigated",
  });
  state = transition(state, "plan", plan);
  equal(state.planVersion, 3);
  equal(state.planningContext?.automaticRevisionConsumed, false);
  rejects(
    () => transition(state, "approve", { planVersion: 3, request: "Approve" }),
    "needs a review",
  );
});

Deno.test("a reopened concern can persist, and downgraded findings retain their disposition across a planning rollback", () => {
  const finding = {
    id: "gap",
    severity: "high" as const,
    description: "Caller gap",
    requirement: "Validate caller",
    mechanism: "Caller can skip validation",
    evidence: ["src/caller.rs:20"],
  };
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [finding],
  });
  const input = {
    planVersion: 1,
    reviewFingerprint: reviewFingerprint(state),
    dispositions: [{
      findingId: "gap",
      disposition: "downgraded",
      severity: "medium",
      rationale: "Bounded impact",
      evidence: ["src/guard.rs:10"],
    }],
  };
  state = transition(state, "adjudicate_plan", input);
  equal(transition(state, "adjudicate_plan", input), state);
  validatePlanReview(state, {
    planVersion: 1,
    findings: [{ ...finding, severity: "medium" }],
  });
  rejects(
    () => validatePlanReview(state, { planVersion: 1, findings: [finding] }),
    "new evidence",
  );
  const rolled = rollbackState(state, "plan", crypto.randomUUID());
  equal(previousPlanFindings(rolled)[0].severity, "medium");
  state = transition(state, "plan", plan);
  const reopened = {
    planVersion: 2,
    findings: [{
      ...finding,
      reopening: {
        rationale: "Remote callers affect all sessions",
        evidence: ["src/remote.rs:81"],
      },
    }],
  };
  validatePlanReview(state, reopened);
  state = transition(state, "review_plan", reopened);
  state = transition(state, "plan", plan);
  validatePlanReview(state, { planVersion: 3, findings: [finding] });
});

Deno.test("open findings may escalate, dispositions accumulate, and history keeps one entry per review", () => {
  const finding = {
    id: "gap",
    severity: "medium" as const,
    description: "Caller gap",
  };
  let state = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [finding],
  });
  validatePlanReview(state, {
    planVersion: 1,
    findings: [{
      ...finding,
      severity: "high",
      requirement: "Validate caller",
      mechanism: "Caller can skip validation",
      evidence: ["src/caller.rs:20"],
    }],
  });
  const fingerprint = reviewFingerprint(state);
  const disposition = {
    findingId: "gap",
    rationale: "Guard exists",
    evidence: ["src/guard.rs:10"],
  };
  state = transition(state, "adjudicate_plan", {
    planVersion: 1,
    reviewFingerprint: fingerprint,
    dispositions: [{ ...disposition, disposition: "rejected" }],
  });
  state = transition(state, "adjudicate_plan", {
    planVersion: 1,
    reviewFingerprint: fingerprint,
    dispositions: [{
      ...disposition,
      disposition: "downgraded",
      severity: "low",
    }],
  });
  equal(effectivePlanFindings(state)[0].resolution, "Guard exists");
  equal(effectivePlanFindings(state)[0].severity, "low");
  state = transition(state, "plan", plan);
  state = transition(state, "review_plan", { planVersion: 2, findings: [] });
  state = transition(state, "plan", plan);
  equal(
    state.planningContext!.history.map((h) => [h.plan.version, !!h.review]),
    [[1, true], [2, true]],
  );
});

Deno.test("UX review requires a real distinct assessment and matching technical review", () => {
  const state = reviewed();
  const ux = state.uxReview!;
  for (const impact of ["material", "no_material_impact"] as const) {
    const next = transition(state, "review_ux", {
      ...ux,
      assessment: { ...ux.assessment, impact },
    });
    equal(next.uxReview?.assessment.impact, impact);
    equal(next.codeReview, state.codeReview);
    equal(next.implementation?.head, head);
  }
  for (
    const assessment of [undefined, {}, { ...ux.assessment, summary: " " }, {
      ...ux.assessment,
      assessedPaths: [],
    }]
  ) {
    rejects(
      () => transition(state, "review_ux", { ...ux, assessment }),
      "assessment",
    );
  }
  rejects(
    () => transition(state, "review_ux", { ...ux, steps: review.steps }),
    "Unrecognized key",
  );
  rejects(() =>
    transition(state, "review_ux", {
      ...ux,
      findings: [
        { id: "same", severity: "low", description: "One" },
        { id: "same", severity: "low", description: "Two" },
      ],
    }), "unique");
  rejects(
    () => transition(implementing(), "review_ux", ux),
    "current technical review",
  );
  rejects(
    () => transition(state, "review_ux", { ...ux, commit: changedHead }),
    "same approved",
  );
});

Deno.test("missing and stale UX evidence cannot verify authorize or begin merge", () => {
  for (
    const kind of [
      "missing",
      "commit",
      "plan",
    ] as const
  ) {
    const state = reviewed();
    if (kind === "missing") delete state.uxReview;
    if (kind === "commit") state.uxReview!.commit = changedHead;
    if (kind === "plan") state.uxReview!.planVersion++;
    const message = "Current UX review";
    rejects(() => transition(state, "verify", verification(state)), message);
    rejects(
      () => transition(state, "ready", { commit: head, mergeRequest: "Merge" }),
      message,
    );
    state.phase = "ready";
    state.mergeAuthorization = {
      commit: head,
      planVersion: 1,
      request: "Old authorization",
    };
    rejects(
      () =>
        transition(state, "begin_merge", {
          attempt: {
            id: "a6da10b0-c980-4b82-b920-640238095f1b",
            originalHead: head,
            startedAt: "2026-11-03T12:00:00.000Z",
          },
        }),
      message,
    );
  }
});

Deno.test("UX rollback retains technical evidence only and legacy landed receipts remain facts", () => {
  const state = verified();
  const id = "a6da10b0-c980-4b82-b920-640238095f1b";
  const next = rollbackState(state, "review_ux", id);
  equal(next.codeReview, state.codeReview);
  equal(next.implementation?.head, head);
  assert(!next.uxReview && !next.verification && !next.mergeAuthorization);
  const fresh = transition(next, "review_ux", state.uxReview);
  rejects(
    () => transition(fresh, "ready", { commit: head, mergeRequest: "Merge" }),
    "Run verify",
  );
  const legacy = done();
  delete legacy.uxReview;
  for (const step of ["merge", "summarize"] as const) {
    const resumed = rollbackState(legacy, step, id);
    equal(resumed.receipt, legacy.receipt);
    equal(resumed.phase, "merged");
    assert(!resumed.uxReview);
  }
  for (
    const next of [
      transition(state, "review_code", review),
      transition(state, "repair", { reason: "Repair" }),
      refreshIssue(state, { ...issue, digest: "e".repeat(64) }),
    ]
  ) assert(!next.uxReview && !next.verification && !next.mergeAuthorization);
});

Deno.test("failed UX advisory checks block only the legacy reviewer-reported gate", () => {
  const state = reviewed();
  state.uxReview!.preliminaryChecks = [{
    command: "interaction",
    result: "failed",
    summary: "Failure observed",
  }];
  const old = legacy(state);
  rejects(
    () => transition(old, "ready", { commit: head, mergeRequest: "Merge" }),
    "failed preliminary",
  );
  equal(
    transition(transition(state, "verify", verification(state)), "ready", {
      commit: head,
      mergeRequest: "Merge",
    }).phase,
    "ready",
  );
});

Deno.test("rollback cannot retain stale technical or UX review as current prerequisites", () => {
  const id = "a6da10b0-c980-4b82-b920-640238095f1b";
  const state = verified();
  state.codeReview!.commit = changedHead;
  rejects(
    () => rollbackState(state, "review_ux", id),
    "Restart review_code first",
  );
  const ux = verified();
  ux.uxReview!.planVersion++;
  rejects(() => rollbackState(ux, "ready", id), "Current UX review");
});

const decisionId = "dc5a9964-b7cf-4dd5-86a5-bfbc7438dc9d";
function findingsState() {
  const state = reviewed();
  state.codeReview!.findings = [{
    id: "same",
    severity: "critical",
    description: "Technical loss",
    evidence: ["a.ts:1"],
  }];
  state.uxReview!.findings = [{
    id: "same",
    severity: "low",
    description: "Unclear feedback",
    evidence: ["b.ts:2"],
  }];
  return state;
}
function selectRepairs(state: LifecycleState) {
  return transition(state, "decide_review", {
    id: decisionId,
    reviewFingerprint: codeReviewFingerprint(state),
    request: "Plan the technical fix; ignore the UX finding",
    repair: [{ role: "review_code", findingId: "same" }],
    ignore: [{ role: "review_ux", findingId: "same" }],
  });
}
Deno.test("medium and higher findings require user direction and can be accepted without fabricating resolution", () => {
  for (const severity of ["medium", "high", "critical"] as const) {
    let state = findingsState();
    state.codeReview!.findings[0].severity = severity;
    rejects(
      () => transition(state, "verify", verification(state)),
      "user's decision",
    );
    state = transition(state, "decide_review", {
      id: decisionId,
      reviewFingerprint: codeReviewFingerprint(state),
      request: "Accept both findings",
      repair: [],
      ignore: [{ role: "review_code", findingId: "same" }, {
        role: "review_ux",
        findingId: "same",
      }],
    });
    state = transition(state, "verify", verification(state));
    state = transition(state, "ready", {
      commit: head,
      mergeRequest: "Merge with both findings outstanding",
    });
    equal(state.codeReview!.findings[0].resolution, undefined);
    equal(state.uxReview!.findings[0].resolution, undefined);
    equal(
      state.mergeAuthorization!.request,
      "Merge with both findings outstanding",
    );
    state = transition(state, "begin_merge", {
      attempt: {
        id: decisionId,
        originalHead: head,
        startedAt: "2026-11-08T00:00:00.000Z",
      },
    });
    equal(state.phase, "ready");
  }
});
const nit = {
  id: "nit",
  severity: "low" as const,
  description: "Naming nit",
  evidence: ["src/lib.rs:3"],
  affectedPaths: ["src/lib.rs"],
};
Deno.test("low findings become follow-ups that need no decision and stay unresolved", () => {
  let state = transition(implementing(), "review_code", {
    ...review,
    findings: [nit],
  });
  equal(pendingReviewFindings(state), []);
  equal(activeFollowUps(state).map((f) => f.finding.findingId), ["nit"]);
  equal(activeFollowUps(state)[0].commit, head);
  equal(priorFindingObligations(state, "review_code"), []);
  state = withUx(state);
  state = transition(state, "verify", verification(state));
  state = transition(state, "ready", {
    commit: head,
    mergeRequest: "Merge with the nit deferred",
  });
  equal(state.phase, "ready");
  equal(state.codeReview!.findings[0].resolution, undefined);
  equal(activeFollowUps(state).length, 1);

  // A later report at a blocking severity needs a decision again.
  let raised = transition(implementing(), "review_code", {
    ...review,
    findings: [nit],
  });
  raised = transition(raised, "review_code", {
    ...review,
    findings: [{ ...nit, severity: "medium" }],
  });
  equal(activeFollowUps(raised), []);
  equal(raised.reviewFollowUps!.length, 1);
  equal(raised.reviewFollowUps![0].detail.severity, "medium");
  equal(pendingReviewFindings(raised).map((f) => f.findingId), ["nit"]);

  // Selecting a follow-up for repair takes it out of the deferred list.
  const withNit = withUx(
    transition(implementing(), "review_code", { ...review, findings: [nit] }),
  );
  const selected = transition(withNit, "decide_review", {
    id: decisionId,
    reviewFingerprint: codeReviewFingerprint(withNit),
    request: "Fix the nit too",
    repair: [{ role: "review_code", findingId: "nit" }],
    ignore: [],
  });
  equal(activeFollowUps(selected), []);
  // A review after that repair that reports it again defers it again.
  const reported = structuredClone(selected);
  reported.reviewFollowUps![0].commit = "f".repeat(40);
  equal(activeFollowUps(reported).map((f) => f.finding.findingId), ["nit"]);
});
Deno.test("explicit merge sign-off accepts remaining legacy review findings but never failed checks", () => {
  const state = legacy(findingsState());
  const ready = transition(state, "ready", {
    commit: head,
    mergeRequest: "Merge accepting all findings",
  });
  equal(ready.reviewDecisions!.at(-1)!.ignore.length, 2);
  const failed = legacy(findingsState());
  failed.uxReview!.preliminaryChecks = [{
    command: "test",
    result: "failed",
    summary: "Failure",
  }];
  rejects(
    () =>
      transition(failed, "ready", {
        commit: head,
        mergeRequest: "Merge anyway",
      }),
    "failed preliminary",
  );
});
Deno.test("review decisions reject stale identity unknown findings duplicates and conflicting replay", () => {
  const state = findingsState();
  const input = {
    id: decisionId,
    reviewFingerprint: codeReviewFingerprint(state),
    request: "Plan this fix",
    repair: [{ role: "review_code", findingId: "same" }],
    ignore: [],
  };
  rejects(
    () =>
      transition(state, "decide_review", {
        ...input,
        reviewFingerprint: "0".repeat(64),
      }),
    "stale",
  );
  rejects(
    () =>
      transition(state, "decide_review", {
        ...input,
        repair: [{ role: "review_code", findingId: "missing" }],
      }),
    "Unknown",
  );
  rejects(
    () =>
      transition(state, "decide_review", { ...input, ignore: input.repair }),
    "distinct",
  );
  const selected = transition(state, "decide_review", input);
  equal(transition(selected, "decide_review", input), selected);
  rejects(
    () =>
      transition(selected, "decide_review", { ...input, request: "different" }),
    "already used",
  );
});
const repairCheck = {
  id: "repair",
  command: ["cargo", "x", "test", "-p", "demo", "-E", "test(repair)"],
  covers: ["review_code/same"],
};
function passedChecks(state: LifecycleState, commit: string) {
  const record = verification(state, undefined, commit);
  record.verification.checks = verificationPlan(state).checks!.map((
    check,
  ) => ({
    ...check,
    exitCode: 0,
    durationMs: 1,
    log: check.id,
    worktreeUnchanged: true,
    status: "passed" as const,
  }));
  return record;
}
Deno.test("selected repairs implement directly, need fresh review and verify plan plus repair checks", () => {
  let state = selectRepairs(findingsState());
  rejects(
    () => transition(state, "ready", { commit: head, mergeRequest: "Merge" }),
    "Finish or roll back",
  );
  rejects(
    () =>
      transition(state, "implement_review_fixes", {
        commit: changedHead,
        summary: "Fix",
        checks: [{ ...repairCheck, id: "crate" }],
      }),
    "reuses an approved plan check ID",
  );
  rejects(
    () =>
      transition(state, "implement_review_fixes", {
        commit: changedHead,
        summary: "Fix",
        scopeChanges: ["Also rewrite the parser"],
      }),
    "report a finding that needs broader work as unresolved",
  );
  const original = state.plan;
  state = transition(state, "implement_review_fixes", {
    commit: changedHead,
    summary: "Fixed the selected defect",
    checks: [repairCheck],
  });
  equal(state.plan, original);
  equal(state.reviewDecisions![0].plan, undefined);
  equal(state.reviewDecisions![0].approval, undefined);
  equal(state.codeReview, undefined);
  equal(state.uxReview, undefined);
  equal(state.verification, undefined);
  rejects(
    () =>
      transition(state, "ready", {
        commit: changedHead,
        mergeRequest: "Merge",
      }),
    "reviewed commit",
  );
  state = transition(state, "review_code", { ...review, commit: changedHead });
  state = withUx(state);
  const checks = verificationPlan(state).checks!;
  equal(checks.map((c) => c.id), ["crate", "docs", `${decisionId}-0`]);
  equal(checks[2].command, repairCheck.command);
  state = transition(state, "verify", passedChecks(state, changedHead));
  state = transition(state, "ready", {
    commit: changedHead,
    mergeRequest: "Merge fixed code",
  });
  equal(state.phase, "ready");
  equal(state.reviewDecisions![0].codeReview.findings[0].resolution, undefined);
});
Deno.test("a legacy repair plan never gates repair and its checks count only when approved", () => {
  const planned = transition(
    selectRepairs(findingsState()),
    "plan_review_fixes",
    plan,
  );
  const repair = (state: LifecycleState) =>
    withUx(
      transition(
        transition(state, "implement_review_fixes", {
          commit: changedHead,
          summary: "Fixed",
        }),
        "review_code",
        { ...review, commit: changedHead },
      ),
    );
  // Waiting at approve_review_fixes: drive now repairs without the approval.
  equal(verificationPlan(repair(planned)).checks!.length, 2);
  const approved = transition(planned, "approve_review_fixes", {
    id: decisionId,
    handoffId: decisionId,
    request: "Implement these repairs",
  });
  equal(
    verificationPlan(repair(approved)).checks!.map((c) => c.id),
    ["crate", "docs", `${decisionId}-0`, `${decisionId}-1`],
  );
});
const bug = {
  id: "bug",
  severity: "high" as const,
  description: "Loses input on resize",
  evidence: ["src/lib.rs:10"],
  affectedPaths: ["src/lib.rs"],
};
const style = {
  id: "style",
  severity: "medium" as const,
  description: "Inconsistent error wording",
  evidence: ["src/lib.rs:20"],
  affectedPaths: ["src/lib.rs"],
};
function codeStage(findings = [bug, style]) {
  return transition(implementing(), "review_code", {
    ...review,
    findings,
    baseline: {
      head,
      main: "d".repeat(40),
      mergeBase: "d".repeat(40),
      featureDiff: "feature",
      ancestry: "initial",
      baselineChanged: false,
      limitations: [],
    },
  });
}
function decide(
  state: LifecycleState,
  repair: string[],
  ignore: string[] = [],
  id = decisionId,
) {
  return transition(state, "decide_review", {
    id,
    reviewFingerprint: codeReviewFingerprint(state),
    request: "Repair the selected findings",
    repair: repair.map((findingId) => ({ role: "review_code", findingId })),
    ignore: ignore.map((findingId) => ({ role: "review_code", findingId })),
  });
}
const deltaBaseline = {
  main: "d".repeat(40),
  mergeBase: "d".repeat(40),
  head: changedHead,
  featureDiff: "",
  previousHead: head,
  delta: "repair",
  baselineComparison: "same" as const,
  ancestry: "descendant" as const,
  baselineChanged: false,
  limitations: [],
  deltaPaths: ["src/lib.rs"],
};
Deno.test("code findings require UX before repair selection", () => {
  let state = codeStage();
  rejects(
    () => transition(state, "verify", verification(state)),
    "Current UX review",
  );
  equal(pendingReviewFindings(state).map((f) => f.findingId), ["bug", "style"]);
  rejects(() => decide(state, ["bug"]), "Current UX review");
  state = decide(withUx(state), ["bug", "style"]);
  equal(state.reviewDecisions![0].uxReview?.commit, head);
  equal(state.reviewDecisions![0].generation, `${issue.digest}:0`);
  equal(activeReviewFix(state)?.id, decisionId);
  state = transition(state, "implement_review_fixes", {
    commit: changedHead,
    summary: "Fixed both",
  });
  state = transition(state, "review_code", { ...review, commit: changedHead });
  equal(pendingReviewFindings(state), []);
  state = withUx(state);
  state = transition(state, "verify", passedChecks(state, changedHead));
  equal(state.verification!.status, "passed");
});
Deno.test("re-reviews after a repair pass are delta-scoped to the repair diff", () => {
  const repaired = transition(
    decide(withUx(codeStage()), ["bug", "style"]),
    "implement_review_fixes",
    {
      commit: changedHead,
      summary: "Fixed both",
    },
  );
  const scope = reviewScope(repaired, "review_code", deltaBaseline);
  assert(scope.kind === "delta");
  equal(scope.base, head);
  equal(scope.paths, ["src/lib.rs"]);
  equal(scope.findings.map((f) => f.findingId), ["bug", "style"]);
  // Missing UX baseline, divergent history, missing paths and rollback are full.
  equal(reviewScope(repaired, "review_ux", deltaBaseline), { kind: "full" });
  equal(
    reviewScope(repaired, "review_code", {
      ...deltaBaseline,
      ancestry: "divergent",
    }),
    { kind: "full" },
  );
  equal(
    reviewScope(repaired, "review_code", {
      ...deltaBaseline,
      deltaPaths: [],
    }),
    { kind: "full" },
  );
  equal(
    reviewScope(repaired, "review_code", {
      ...deltaBaseline,
      previousHead: "e".repeat(40),
    }),
    { kind: "full" },
  );
  const rolledBack = rollbackState(
    repaired,
    "review_code",
    "a6da10b0-c980-4b82-b920-640238095f1b",
  );
  equal(reviewScope(rolledBack, "review_code", deltaBaseline), {
    kind: "full",
  });

  const outcomes = scope.findings.map((finding) => ({
    finding,
    outcome: "verified_fixed" as const,
    rationale: "The repair diff handles it",
    evidence: ["src/lib.rs:12"],
  }));
  const deltaReview = {
    ...review,
    commit: changedHead,
    scope,
    priorFindings: outcomes,
  };
  rejects(
    () =>
      transition(repaired, "review_code", {
        ...deltaReview,
        findings: [{
          id: "unrelated",
          severity: "medium",
          description: "Pre-existing README gap",
          evidence: ["README.md:1"],
          affectedPaths: ["README.md"],
        }],
      }),
    "Delta re-review reports only regressions in the repair diff",
  );
  const regressed = transition(repaired, "review_code", {
    ...deltaReview,
    findings: [{
      id: "regression",
      severity: "high",
      description: "The repair drops the trailing newline",
      evidence: ["src/lib.rs:12"],
      affectedPaths: ["src/lib.rs", "src/caller.rs"],
    }],
  });
  equal(regressed.codeReview!.scope, scope);
  // Reviewers' "./path" and "path:line" forms name the same changed path.
  transition(repaired, "review_code", {
    ...deltaReview,
    findings: [{
      id: "regression",
      severity: "high",
      description: "The repair drops the trailing newline",
      evidence: ["src/lib.rs:12"],
      affectedPaths: ["./src/lib.rs:12"],
    }],
  });
  equal(pendingReviewFindings(regressed).map((f) => f.findingId), [
    "regression",
  ]);
});
Deno.test("an ignored finding carries forward through compaction and delta re-reviews until it changes", async () => {
  const first = withUx(codeStage());
  const refs = priorImplementationFindings(first).map((p) => p.ref);
  const [bugRef, styleRef] = refs;
  const imported = transition(
    decide(first, ["bug"], ["style"]),
    "implement_review_fixes",
    {
      commit: changedHead,
      summary: "Fixed the bug",
    },
  );
  const original = reviewScope(imported, "review_code", deltaBaseline);
  assert(original.kind === "delta");
  const store = memoryDiffStore();
  const compacted = await compactState(imported, store);
  assert(compacted.changed);
  equal(reviewScope(compacted.state, "review_code", deltaBaseline), original);
  const { state: repaired } = await compactState(compacted.state, store);
  const scope = reviewScope(repaired, "review_code", deltaBaseline);
  equal(scope, original);
  const rereview = (
    finding: Record<string, unknown>,
    reviewScope: unknown = scope,
  ) =>
    transition(repaired, "review_code", {
      ...review,
      commit: changedHead,
      ...(reviewScope ? { scope: reviewScope } : {}),
      findings: [{ ...style, origin: styleRef, ...finding }],
      priorFindings: [{
        finding: bugRef,
        outcome: "verified_fixed",
        rationale: "Fixed",
        evidence: ["src/lib.rs:10"],
      }, {
        finding: styleRef,
        outcome: "persists",
        rationale: "Unchanged; the user ignored it",
        evidence: ["src/lib.rs:20"],
      }],
    });
  const carried = rereview({});
  equal(carriedIgnores(carried).map((f) => f.findingId), ["style"]);
  equal(pendingReviewFindings(carried), []);
  equal(carried.codeReview!.findings[0].resolution, undefined);
  // UX review can run, and the merge gate accepts the carried ignore.
  const merged = transition(
    withUx(carried),
    "verify",
    passedChecks(withUx(carried), changedHead),
  );
  equal(merged.verification!.status, "passed");
  // A raised severity, a reopening or a full review asks again.
  equal(
    pendingReviewFindings(rereview({ severity: "high" })).map((f) =>
      f.findingId
    ),
    ["style"],
  );
  equal(
    pendingReviewFindings(
      rereview({
        reopening: { rationale: "Now user-visible", evidence: ["new.ts:1"] },
      }),
    ).map((f) => f.findingId),
    ["style"],
  );
  equal(
    pendingReviewFindings(rereview({}, null)).map((f) => f.findingId),
    ["style"],
  );
});
Deno.test("changed review evidence and rollback require renewed acceptance", () => {
  let state = findingsState();
  state = transition(state, "decide_review", {
    id: decisionId,
    reviewFingerprint: codeReviewFingerprint(state),
    request: "Ignore both",
    repair: [],
    ignore: [{ role: "review_code", findingId: "same" }, {
      role: "review_ux",
      findingId: "same",
    }],
  });
  const accepted = state;
  state = transition(state, "review_ux", {
    ...state.uxReview!,
    assessment: { ...state.uxReview!.assessment, summary: "New evidence" },
  });
  rejects(
    () => transition(state, "verify", verification(state)),
    "user's decision",
  );
  state = rollbackState(accepted, "ready", decisionId);
  rejects(
    () => transition(state, "verify", verification(state)),
    "user's decision",
  );
});

Deno.test("refreshImpact is automatic only before any approval and lists invalidated authorizations", () => {
  const changed = { ...issue, note: "Changed", digest: "e".repeat(64) };
  const triaging = createState(issue);
  const classified = transition(triaging, "triage", {
    classification: "bug",
    summary: "Confirmed reproduction",
  });
  const reviewedPlan = transition(planned(), "review_plan", {
    planVersion: 1,
    findings: [],
  });
  for (const state of [triaging, classified, planned(), reviewedPlan]) {
    equal(refreshImpact(state, changed), {
      automatic: true,
      refreshable: true,
      changes: ["- Acceptance criteria", "+ Changed"],
      invalidates: [],
    });
  }
  const approved = transition(reviewedPlan, "approve", {
    planVersion: 1,
    request: "Implement this plan",
  });
  const approval = 'plan approval for version 1: "Implement this plan"';
  equal(refreshImpact(approved, changed), {
    automatic: false,
    refreshable: true,
    changes: ["- Acceptance criteria", "+ Changed"],
    invalidates: [approval],
  });

  // A decision with an approved repair plan, then a passed verification.
  let repaired = selectRepairs(findingsState());
  repaired = transition(repaired, "plan_review_fixes", plan);
  repaired = transition(repaired, "approve_review_fixes", {
    id: decisionId,
    handoffId: decisionId,
    request: "Implement these repairs",
  });
  equal(repaired.phase, "implementing");
  equal(refreshImpact(repaired, changed).invalidates, [
    approval,
    `review decision ${decisionId}: "Plan the technical fix; ignore the UX finding"`,
    `repair-plan approval for ${decisionId}: "Implement these repairs"`,
  ]);
  const passed = verified();
  equal(refreshImpact(passed, changed).invalidates, [
    approval,
    `passed verification ${passed.verification!.id}`,
  ]);
  const authorized = ready();
  const impact = refreshImpact(authorized, changed);
  equal(impact.refreshable, true);
  equal(impact.automatic, false);
  assert(
    impact.invalidates.includes(
      `merge authorization for ${head}: "Merge this issue"`,
    ),
  );
  const attempting = transition(ready(), "begin_merge", {
    attempt: {
      id: "a6da10b0-c980-4b82-b920-640238095f1a",
      originalHead: head,
      startedAt: "2026-11-03T12:00:00.000Z",
    },
  });
  const merged = structuredClone(done());
  merged.phase = "merged";
  delete merged.outcome;
  for (const state of [attempting, merged, done()]) {
    const result = refreshImpact(state, changed);
    equal([result.refreshable, result.automatic], [false, false]);
  }

  // Revoked consent and earlier plan versions' decisions bind nothing current.
  const rolledBack = rollbackState(
    repaired,
    "plan",
    "a6da10b0-c980-4b82-b920-640238095f1b",
  );
  equal(rolledBack.phase, "planning");
  equal(refreshImpact(rolledBack, changed).invalidates, []);
  equal(refreshImpact(rolledBack, changed).automatic, true);
  // Re-approving the same plan version would reuse its repair decisions.
  const reapproving = rollbackState(
    repaired,
    "approve",
    "a6da10b0-c980-4b82-b920-640238095f1c",
  );
  equal(reapproving.phase, "planning");
  equal(refreshImpact(reapproving, changed).automatic, false);
  equal(refreshImpact(reapproving, changed).invalidates.length, 2);
});

Deno.test("refreshImpact describes title, capped note and digest-only changes", () => {
  const state = createState({ ...issue, note: "keep\nold one\n  old two  " });
  equal(
    refreshImpact(state, {
      ...issue,
      text: "Renamed issue",
      note: "keep\nnew one",
      digest: "e".repeat(64),
    }).changes,
    [
      'Title: "Fix issue" -> "Renamed issue"',
      "- old one",
      "- old two",
      "+ new one",
    ],
  );
  const many = Array.from({ length: 45 }, (_, index) => `line ${index}`);
  const capped = refreshImpact(state, {
    ...state.issue,
    note: ["keep", ...many].join("\n"),
    digest: "e".repeat(64),
  }).changes;
  equal(capped.length, 41);
  equal(capped.slice(0, 2), ["- old one", "- old two"]);
  equal(capped.at(-1), "(+7 more lines)");
  equal(
    refreshImpact(state, { ...state.issue, digest: "e".repeat(64) }).changes,
    ["Agenda digest changed with identical title and note"],
  );
  equal(
    refreshImpact(state, {
      ...state.issue,
      note: "old one\nkeep\nold two",
      digest: "e".repeat(64),
    }).changes,
    ["Note whitespace or line order changed"],
  );
});
