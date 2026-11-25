import { canonical } from "../_lib/canonical.ts";
import { type PlanMetrics, planMetrics } from "../_lib/convergence.ts";
import {
  createState,
  type Issue,
  type LifecycleState,
  type Plan,
  refreshIssue,
  rollbackState,
  StateSchema,
  transition,
} from "../_lib/lifecycle.ts";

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
function close(actual: number | null, expected: number): void {
  assert(
    actual !== null && Math.abs(actual - expected) < 1e-9,
    `${actual} != ${expected}`,
  );
}

const issue: Issue = {
  workspace: "default",
  itemId: 229,
  text: "Compute plan revision metrics",
  note: "Acceptance criteria",
  digest: "c".repeat(64),
};

type Severity = "low" | "medium" | "high" | "critical";
type Finding = {
  id: string;
  severity: Severity;
  description: string;
  resolution?: string;
};
type Review = { planVersion: number; findings: Finding[] };
type Entry = { generation: number; plan: Plan; review?: Review };

const SEVERITIES: Severity[] = ["low", "medium", "high", "critical"];
/** F<n> has a fixed severity, so counts follow from the IDs a review lists. */
function finding(id: string, severity?: Severity): Finding {
  const n = Number(id.slice(1));
  return {
    id,
    severity: severity ?? SEVERITIES[(n - 1) % 4],
    description: `Concern ${id}`,
  };
}
function review(planVersion: number, ids: string[]): Review {
  return { planVersion, findings: ids.map((id) => finding(id)) };
}

/** Steps split the files with one file repeated across them. */
function planOf(
  version: number,
  files: string[],
  { checks = 1, legacy = false } = {},
): Plan {
  const half = Math.ceil(files.length / 2);
  const steps = [
    {
      id: "first",
      description: `First ${version}`,
      files: files.slice(0, half),
    },
    {
      id: "second",
      description: `Second step of ${version}`,
      files: files.slice(Math.max(0, half - 1)),
    },
  ];
  return {
    summary: `Plan ${version}`,
    steps,
    testingStrategy: "Focused unit tests",
    version,
    ...(legacy ? {} : {
      checks: Array.from({ length: checks }, (_, i) => ({
        id: `check-${i}`,
        command: ["deno", "test"],
        covers: ["first"],
      })),
    }),
  };
}
const DIRS = ["yinz-screen", "yinz-tab", "extensions", "docs"];
/** File 0 is a root file grouped under '.'. */
function fileList(count: number): string[] {
  return Array.from(
    { length: count },
    (_, i) => i === 0 ? "Cargo.toml" : `${DIRS[i % 4]}/src/file${i}.rs`,
  );
}

function stateWith(
  {
    generation = 0,
    history = [],
    plan,
    planReview,
  }: {
    generation?: number;
    history?: Entry[];
    plan?: Plan;
    planReview?: Review;
  },
): LifecycleState {
  return StateSchema.parse({
    issue,
    phase: plan ? "planning" : "triaging",
    planVersion: Math.max(
      0,
      plan?.version ?? 0,
      ...history.map((entry) => entry.plan.version),
    ),
    planningContext: {
      generation,
      initialPlanVersion: 0,
      automaticRevisionConsumed: false,
      userFeedback: [],
      history: history.map((entry) => ({ ...entry, adjudications: [] })),
      adjudications: [],
      acceptedDecisions: [],
    },
    ...(plan ? { plan } : {}),
    ...(planReview ? { planReview } : {}),
  });
}

/** planMetrics must leave its input JSON-identical. */
function metrics(state: LifecycleState): PlanMetrics {
  const before = JSON.stringify(state);
  const absent = state.planningContext === undefined;
  const result = planMetrics(state);
  equal(JSON.stringify(state), before);
  if (absent) assert(state.planningContext === undefined);
  return result;
}
const field = <K extends keyof PlanMetrics["versions"][number]>(
  result: PlanMetrics,
  key: K,
) => result.versions.map((record) => record[key]);

Deno.test("reproduces the reference note's first three versions", () => {
  const ids = (from: number, to: number) =>
    Array.from({ length: to - from + 1 }, (_, i) => `F${from + i}`);
  const state = stateWith({
    history: [
      {
        generation: 0,
        plan: planOf(1, fileList(25), { checks: 1 }),
        review: review(1, ids(1, 10)),
      },
      {
        generation: 0,
        plan: planOf(2, fileList(47), { checks: 2 }),
        review: review(2, ["F1", "F2", ...ids(11, 16)]),
      },
    ],
    plan: planOf(3, fileList(70), { checks: 3 }),
    planReview: review(3, ["F3", "F11", ...ids(17, 22)]),
  });
  const result = metrics(state);
  equal(result.generation, 0);
  equal(result.firstVersion, 1);
  equal(field(result, "version"), [1, 2, 3]);
  equal(field(result, "files"), [25, 47, 70]);
  equal(result.versions.map((v) => v.newFindingIds.length), [10, 6, 6]);
  equal(result.versions[1].newFindingIds, ids(11, 16));
  equal(result.versions[2].newFindingIds, ids(17, 22));
  equal(field(result, "directories"), [5, 5, 5]);
  equal(field(result, "checks"), [1, 2, 3]);
  equal(field(result, "findingsBySeverity"), [
    { low: 3, medium: 3, high: 2, critical: 2 },
    { low: 2, medium: 2, high: 2, critical: 2 },
    { low: 2, medium: 2, high: 3, critical: 1 },
  ]);
  equal(result.versions[0].steps, [
    { id: "first", descriptionLength: "First 1".length, files: 13 },
    { id: "second", descriptionLength: "Second step of 1".length, files: 13 },
  ]);
  const files = result.versions.map((v) => v.ratios.files);
  close(files[0], 1);
  close(files[1], 47 / 25);
  close(files[2], 70 / 25);
  close(result.versions[0].ratios.size, 1);
  const [one, , three] = result.versions;
  close(three.ratios.size, three.sizeBytes / one.sizeBytes);
  assert(three.sizeBytes > one.sizeBytes);
});

Deno.test("a state without history or plans returns no versions", () => {
  const fresh = createState(issue);
  for (
    const state of [fresh, stateWith({}), stateWith({ generation: 2 })]
  ) {
    const result = metrics(state);
    equal(result.versions, []);
    equal(result.firstVersion, null);
  }
  equal(metrics(fresh).generation, 0);
  equal(metrics(stateWith({ generation: 2 })).generation, 2);
});

Deno.test("one unreviewed version has defined ratios of 1", () => {
  const plan: Plan = {
    ...planOf(1, ["src/a.rs", "src/b.rs"]),
    steps: [{ id: "only", description: "Résumé", files: ["src/a.rs"] }, {
      id: "next",
      description: "Next",
      files: ["src/a.rs", "src/b.rs", "src/a.rs"],
    }],
  };
  const result = metrics(stateWith({ plan }));
  equal(result.firstVersion, 1);
  const [record] = result.versions;
  equal(record.findingsBySeverity, null);
  equal(record.openFindingsBySeverity, null);
  equal(record.newFindingIds, []);
  equal(record.ratios, { size: 1, files: 1 });
  equal(record.files, 2);
  equal(record.directories, 1);
  // Size counts UTF-8 bytes; description length counts JS string units.
  equal(record.sizeBytes, canonical(plan).length + 2);
  equal(record.steps, [
    { id: "only", descriptionLength: 6, files: 1 },
    { id: "next", descriptionLength: 4, files: 2 },
  ]);
});

Deno.test("a version without a review between reviewed versions", () => {
  const result = metrics(stateWith({
    history: [
      {
        generation: 0,
        plan: planOf(1, fileList(4)),
        review: review(1, ["F1", "F2"]),
      },
      { generation: 0, plan: planOf(2, fileList(6)) },
    ],
    plan: planOf(3, fileList(8)),
    planReview: review(3, ["F1", "F3"]),
  }));
  equal(field(result, "version"), [1, 2, 3]);
  equal(field(result, "findingsBySeverity"), [
    { low: 1, medium: 1, high: 0, critical: 0 },
    null,
    { low: 1, medium: 0, high: 1, critical: 0 },
  ]);
  equal(field(result, "newFindingIds"), [["F1", "F2"], [], ["F3"]]);
});

Deno.test("a second generation counts only its own entries", () => {
  const generationZero: Entry[] = [
    {
      generation: 0,
      plan: planOf(1, fileList(20)),
      review: review(1, ["F1"]),
    },
    {
      generation: 0,
      plan: planOf(2, fileList(30)),
      review: review(2, ["F2"]),
    },
    { generation: 0, plan: planOf(3, fileList(40)) },
  ];
  const result = metrics(stateWith({
    generation: 1,
    history: [...generationZero, {
      generation: 1,
      plan: planOf(4, fileList(4)),
      review: review(4, ["F2", "F4"]),
    }],
    plan: planOf(5, fileList(8)),
    planReview: review(5, ["F4", "F5"]),
  }));
  equal(result.generation, 1);
  equal(result.firstVersion, 4);
  equal(field(result, "version"), [4, 5]);
  // F2 was reported only in generation 0, so it is new in generation 1.
  equal(field(result, "newFindingIds"), [["F2", "F4"], ["F5"]]);
  close(result.versions[1].ratios.files, 2);
  close(result.versions[0].ratios.size, 1);

  // A new generation before its first plan has no versions yet.
  const before = metrics(stateWith({ generation: 1, history: generationZero }));
  equal(before.versions, []);
  equal(before.firstVersion, null);
});

Deno.test("an ID that reappears after an absent version is not new", () => {
  const result = metrics(stateWith({
    history: [
      {
        generation: 0,
        plan: planOf(1, fileList(3)),
        review: review(1, ["F1", "F2"]),
      },
      {
        generation: 0,
        plan: planOf(2, fileList(3)),
        review: review(2, ["F2"]),
      },
    ],
    plan: planOf(3, fileList(3)),
    planReview: review(3, ["F1", "F3"]),
  }));
  equal(field(result, "newFindingIds"), [["F1", "F2"], [], ["F3"]]);
});

const UUIDS = Array.from(
  { length: 4 },
  (_, i) => `00000000-0000-4000-8000-00000000000${i}`,
);
function content(files: string[]) {
  const { version: _, ...rest } = planOf(0, files);
  return rest;
}
function classified(): LifecycleState {
  return transition(createState(issue), "triage", {
    classification: "feature",
    summary: "Add plan metrics",
  });
}

Deno.test("archive shapes from real transitions keep one record per version", () => {
  let state = transition(classified(), "plan", content(fileList(3)));
  state = transition(state, "review_plan", review(1, ["F1", "F2"]));
  // review_plan archived an unreviewed copy of the current plan.
  equal(state.planningContext!.history.map((h) => !!h.review), [false]);
  const reviewed = metrics(state);
  equal(field(reviewed, "version"), [1]);
  equal(field(reviewed, "newFindingIds"), [["F1", "F2"]]);

  // Rolling back to approve archives an identical reviewed copy and keeps
  // planReview; counts must match the state before the rollback.
  state = rollbackState(state, "approve", UUIDS[0]);
  equal(state.planningContext!.history.map((h) => h.review), [
    state.planReview,
  ]);
  equal(metrics(state), reviewed);

  state = transition(state, "plan", content(fileList(5)));
  state = transition(state, "review_plan", review(2, ["F3"]));
  state = rollbackState(state, "review_plan", UUIDS[1]);
  assert(!state.planReview);
  state = transition(state, "review_plan", review(2, ["F1", "F4"]));
  const rereviewed = metrics(state);
  // v2 uses its re-review. F3, raised only by the superseded review, is
  // earlier for every later version and new for no version.
  equal(field(rereviewed, "version"), [1, 2]);
  equal(field(rereviewed, "newFindingIds"), [["F1", "F2"], ["F4"]]);
  equal(rereviewed.versions[1].findingsBySeverity, {
    low: 1,
    medium: 0,
    high: 0,
    critical: 1,
  });

  // The identical copy also coexists with a superseded review of v2.
  state = rollbackState(state, "approve", UUIDS[2]);
  equal(
    state.planningContext!.history.map((h) => h.review?.findings.length),
    [2, 1, 2],
  );
  equal(metrics(state), rereviewed);

  state = transition(state, "plan", content(fileList(9)));
  state = transition(state, "review_plan", review(3, ["F3", "F5"]));
  const generationZero = metrics(state);
  equal(field(generationZero, "version"), [1, 2, 3]);
  equal(field(generationZero, "files"), [3, 5, 9]);
  equal(field(generationZero, "newFindingIds"), [["F1", "F2"], ["F4"], [
    "F5",
  ]]);

  state = refreshIssue(state, {
    ...issue,
    note: "Changed",
    digest: "d".repeat(64),
  });
  equal(metrics(state).versions, []);
  state = transition(state, "triage", {
    classification: "feature",
    summary: "Add plan metrics",
  });
  state = transition(state, "plan", content(fileList(2)));
  state = transition(state, "review_plan", review(4, ["F1", "F6"]));
  const generationOne = metrics(state);
  equal(generationOne.generation, 1);
  equal(generationOne.firstVersion, 4);
  equal(field(generationOne, "version"), [4]);
  equal(field(generationOne, "newFindingIds"), [["F1", "F6"]]);
  equal(generationOne.versions[0].ratios, { size: 1, files: 1 });
});

Deno.test("a re-review repeating a superseded review is the version's review", () => {
  let state = transition(classified(), "plan", content(fileList(3)));
  state = transition(state, "review_plan", review(1, ["F1"]));
  state = transition(state, "plan", content(fileList(4)));
  state = transition(state, "review_plan", review(2, ["F2"]));
  state = rollbackState(state, "review_plan", UUIDS[0]);
  state = transition(state, "review_plan", review(2, ["F3", "F4"]));
  state = rollbackState(state, "review_plan", UUIDS[1]);
  state = transition(state, "review_plan", review(2, ["F2"]));
  equal(
    state.planningContext!.history.map((h) => h.review?.findings.length),
    [1, 1, 2],
  );
  const result = metrics(state);
  equal(field(result, "version"), [1, 2]);
  equal(result.versions[1].findingsBySeverity, {
    low: 0,
    medium: 1,
    high: 0,
    critical: 0,
  });
  equal(result.versions[1].newFindingIds, ["F2"]);
});

Deno.test("a re-review keeping an ID does not hide it from its version", () => {
  const reworded = (id: string, text: string) => ({
    ...finding(id),
    description: text,
  });
  let direct = transition(classified(), "plan", content(fileList(3)));
  direct = transition(direct, "review_plan", review(1, ["F1"]));
  direct = transition(direct, "plan", content(fileList(4)));
  let state = transition(direct, "review_plan", {
    planVersion: 2,
    findings: [reworded("F2", "First wording")],
  });
  direct = transition(direct, "review_plan", {
    planVersion: 2,
    findings: [reworded("F2", "Second wording"), finding("F3")],
  });

  // The rollback archives the first review, which differs from the re-review
  // that keeps F2 under its ID, so both reviews of v2 stay in history.
  state = rollbackState(state, "review_plan", UUIDS[0]);
  state = transition(state, "review_plan", {
    planVersion: 2,
    findings: [reworded("F2", "Second wording"), finding("F3")],
  });
  equal(
    state.planningContext!.history.map((h) => h.review?.findings.length),
    [1, 1],
  );
  equal(state.planReview?.findings.length, 2);
  const result = metrics(state);
  equal(field(result, "newFindingIds"), [["F1"], ["F2", "F3"]]);
  // The rollback alone does not change the version's numbers.
  equal(
    field(result, "newFindingIds"),
    field(metrics(direct), "newFindingIds"),
  );

  // Both reviews of v2 are earlier for v3.
  state = transition(state, "plan", content(fileList(5)));
  state = transition(state, "review_plan", review(3, ["F2", "F3", "F4"]));
  equal(field(metrics(state), "newFindingIds"), [["F1"], ["F2", "F3"], [
    "F4",
  ]]);
});

Deno.test("legacy plans, root files and empty first versions", () => {
  const empty = planOf(1, [], { legacy: true });
  const result = metrics(stateWith({
    history: [{ generation: 0, plan: empty }],
    plan: planOf(2, ["Cargo.toml", "src/a.rs", "src/b.rs"], { legacy: true }),
    // Reviewer-resolved findings count by their reported severity in
    // findingsBySeverity and are left out of openFindingsBySeverity.
    planReview: {
      planVersion: 2,
      findings: [
        { ...finding("F1"), resolution: "Verified fixed" },
        finding("F2"),
      ],
    },
  }));
  equal(field(result, "checks"), [0, 0]);
  equal(field(result, "files"), [0, 3]);
  equal(field(result, "directories"), [0, 2]);
  equal(result.versions.map((v) => v.ratios.files), [null, null]);
  close(result.versions[0].ratios.size, 1);
  equal(result.versions[1].findingsBySeverity, {
    low: 1,
    medium: 1,
    high: 0,
    critical: 0,
  });
  equal(result.versions[1].openFindingsBySeverity, {
    low: 0,
    medium: 1,
    high: 0,
    critical: 0,
  });
  equal(field(result, "openFindingsBySeverity")[0], null);
});

Deno.test("open counts fall while resolved findings are carried forward", () => {
  const result = metrics(stateWith({
    history: [{
      generation: 0,
      plan: planOf(1, fileList(3)),
      review: review(1, ["F3", "F4"]),
    }],
    plan: planOf(2, fileList(3)),
    planReview: {
      planVersion: 2,
      findings: [
        { ...finding("F3"), resolution: "Verified fixed" },
        { ...finding("F4"), resolution: "Verified fixed" },
        finding("F5"),
      ],
    },
  }));
  equal(field(result, "findingsBySeverity"), [
    { low: 0, medium: 0, high: 1, critical: 1 },
    { low: 1, medium: 0, high: 1, critical: 1 },
  ]);
  equal(field(result, "openFindingsBySeverity"), [
    { low: 0, medium: 0, high: 1, critical: 1 },
    { low: 1, medium: 0, high: 0, critical: 0 },
  ]);
});
