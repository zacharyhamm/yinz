import { canonical } from "../_lib/canonical.ts";
import {
  type FindingRef,
  type PlanMetrics,
  planMetrics,
  type RoundMetrics,
  roundMetrics,
  type RoundView,
} from "../_lib/convergence.ts";
import {
  archiveReviews,
  createState,
  implementationReviewFingerprint,
  type Issue,
  type LifecycleState,
  type Plan,
  priorImplementationFindings,
  refreshIssue,
  rollbackState,
  StateSchema,
  transition,
} from "../_lib/lifecycle.ts";
import { identityKey } from "../_lib/review_continuity.ts";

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

// Round metrics.

const roundIssue: Issue = {
  workspace: "default",
  itemId: 230,
  text: "Compute review round metrics",
  note: "Acceptance criteria",
  digest: "e".repeat(64),
};
const ISSUE_REF = "default/230";
const GENERATION = `${roundIssue.digest}:0`;
const uuid = (n: number) =>
  `00000000-0000-4000-8000-${n.toString(16).padStart(12, "0")}`;
const R0 = uuid(100);
const R1 = uuid(101);
const R2 = uuid(102);
const commitOf = (n: number) => n.toString(16).padStart(40, "0");

type Role = "review_code" | "review_ux";
type RoundFinding = {
  id: string;
  severity: Severity;
  description: string;
  resolution?: string;
  origin?: FindingRef;
};
type Scope =
  | { kind: "full" }
  | { kind: "delta"; base: string; paths: string[]; findings: FindingRef[] };
type CodeReview = NonNullable<LifecycleState["codeReview"]>;
type UxReview = NonNullable<LifecycleState["uxReview"]>;
type AnyReview = CodeReview | UxReview;
type HistoryEntry = NonNullable<LifecycleState["reviewHistory"]>[number];
type Decision = NonNullable<LifecycleState["reviewDecisions"]>[number];

const base = createState(roundIssue);
const fp = (role: Role, review: AnyReview) =>
  implementationReviewFingerprint(base, role, review);

function rf(
  id: string,
  severity: Severity = "medium",
  extra: Partial<RoundFinding> = {},
): RoundFinding {
  return { id, severity, description: `Concern ${id}`, ...extra };
}
/**
 * Parsing orders keys as the schema does, and review fingerprints hash the
 * parsed JSON, so fixtures fingerprint the parsed review.
 */
function parsed<R extends AnyReview>(role: Role, review: R): R {
  const state = StateSchema.parse({
    issue: roundIssue,
    phase: "implementing",
    planVersion: 0,
    [role === "review_code" ? "codeReview" : "uxReview"]: review,
  });
  return (role === "review_code" ? state.codeReview : state.uxReview) as R;
}
function codeReview(
  planVersion: number,
  commit: number,
  findings: RoundFinding[],
  scope?: Scope,
): CodeReview {
  return parsed("review_code", {
    planVersion,
    commit: commitOf(commit),
    steps: [],
    findings,
    ...(scope ? { scope } : {}),
  });
}
function uxReview(
  planVersion: number,
  commit: number,
  findings: RoundFinding[],
  scope?: Scope,
): UxReview {
  return parsed("review_ux", {
    planVersion,
    commit: commitOf(commit),
    findings,
    assessment: {
      impact: "material",
      summary: "Visible change",
      assessedPaths: ["docs/ISSUE_LIFECYCLE.md"],
      limitations: [],
    },
    ...(scope ? { scope } : {}),
  });
}
function delta(commit: number, findings: FindingRef[]): Scope {
  return {
    kind: "delta",
    base: commitOf(commit),
    paths: ["extensions/behaviors/_lib/convergence.ts"],
    findings,
  };
}
/** The identity a finding first reported by `review` has. */
function idOf(role: Role, review: AnyReview, findingId: string): FindingRef {
  return {
    issue: ISSUE_REF,
    role,
    reviewFingerprint: fp(role, review),
    findingId,
  };
}
function archived(
  role: Role,
  review: AnyReview,
  rollbackId?: string,
): HistoryEntry {
  return {
    issueDigest: roundIssue.digest,
    generation: GENERATION,
    ...(rollbackId ? { rollbackId } : {}),
    role,
    fingerprint: fp(role, review),
    reason: "review invalidated",
    review: structuredClone(review),
  };
}
function response(
  finding: FindingRef,
  status: "addressed" | "disputed" | "unresolved",
  rationale: string,
) {
  return {
    finding,
    status,
    rationale,
    affectedPaths: ["extensions/behaviors/_lib/convergence.ts"],
    evidence: ["unit test"],
    checkIds: [],
  };
}
function decision(
  n: number,
  code: CodeReview,
  {
    ux,
    rollbackId,
    repair = [],
    result,
  }: {
    ux?: UxReview;
    rollbackId?: string;
    repair?: { role: Role; findingId: string }[];
    result?: Decision["result"];
  } = {},
): Decision {
  return {
    id: uuid(n),
    reviewFingerprint: fp("review_code", code),
    request: "repair the findings",
    repair,
    ignore: [],
    planVersion: code.planVersion,
    commit: code.commit,
    codeReview: structuredClone(code),
    ...(ux ? { uxReview: structuredClone(ux) } : {}),
    ...(rollbackId ? { rollbackId } : {}),
    ...(result ? { result } : {}),
  };
}
function repaired(
  commit: number,
  responses?: ReturnType<typeof response>[],
): Decision["result"] {
  return {
    summary: "Repaired",
    commit: commitOf(commit),
    ...(responses ? { responses } : {}),
  };
}
function roundState(fields: Record<string, unknown>): LifecycleState {
  return StateSchema.parse({
    issue: roundIssue,
    phase: "implementing",
    ...fields,
  });
}

/** roundMetrics must leave its input canonically identical. */
function rounds(state: LifecycleState): RoundMetrics {
  const before = canonical(state);
  const absent = state.planningContext === undefined;
  const result = roundMetrics(state);
  equal(canonical(state), before);
  if (absent) assert(state.planningContext === undefined);
  driftGuard(state, result);
  return result;
}
/** Whole-digest identities equal priorImplementationFindings' refs. */
function driftGuard(state: LifecycleState, result: RoundMetrics): void {
  const keys = (refs: FindingRef[]) => refs.map(identityKey).sort();
  equal(
    keys(result.issue.findings.map((trend) => trend.finding)),
    keys(priorImplementationFindings(state).map((record) => record.ref)),
  );
}
const roundField = <K extends keyof RoundView["rounds"][number]>(
  view: RoundView,
  key: K,
) => view.rounds.map((round) => round[key]);
const ids = (refs: FindingRef[]) => refs.map((ref) => ref.findingId);
const trendOf = (view: RoundView, ref: FindingRef) => {
  const trend = view.findings.find((t) =>
    identityKey(t.finding) === identityKey(ref)
  );
  assert(trend, `no trend for ${identityKey(ref)}`);
  return trend;
};

/**
 * v9-shaped rounds: a plan version 8 round, a version 9 round abandoned by a
 * rollback, then four version 9 code rounds under the current rollback.
 */
function v9Fixture() {
  const P = (k: number) => `P${k}`;
  const a = codeReview(8, 1, [rf("A1"), rf("A2", "high")]);
  const b = codeReview(9, 2, [rf("B1"), rf("B2", "low")], { kind: "full" });
  const c1 = codeReview(
    9,
    3,
    Array.from(
      { length: 9 },
      (_, i) => rf(P(i + 1), i % 2 ? "high" : "medium"),
    ),
    { kind: "full" },
  );
  const p = (k: number) => idOf("review_code", c1, P(k));
  const carried = (k: number) => ({ ...c1.findings[k - 1], origin: p(k) });
  const c2 = codeReview(9, 4, [
    carried(1),
    { ...carried(2), resolution: "Verified fixed" },
    ...[3, 4, 5, 6, 7, 8, 9].map(carried),
  ], delta(3, [1, 2, 3, 4, 5, 6, 7, 8, 9].map(p)));
  const c3 = codeReview(9, 5, [
    ...[1, 3, 4, 5, 6, 7, 8].map(carried),
    rf("N1", "critical"),
  ], delta(4, [1, 3, 4, 5, 6, 7, 8, 9].map(p)));
  const n1 = idOf("review_code", c3, "N1");
  const c4 = codeReview(9, 6, [
    ...[1, 3, 4, 5, 6, 7, 8].map(carried),
    { ...c3.findings[7], origin: n1 },
    rf("N2"),
  ], delta(5, [...[1, 3, 4, 5, 6, 7, 8].map(p), n1]));
  const n2 = idOf("review_code", c4, "N2");
  const other = {
    ...archived("review_code", codeReview(9, 7, [rf("P1"), rf("Z1")]), R0),
    issueDigest: "f".repeat(64),
    fingerprint: "1".repeat(64),
  };
  const repairF = [{ role: "review_code" as const, findingId: "P1" }];
  const resolved = (k: number) =>
    decision(10 + k, [c1, c2, c3, c4][k - 1], {
      rollbackId: R1,
      repair: repairF,
      result: repaired(20 + k, [
        response(p(1), "unresolved", `r${k}`),
        response(p(2), "addressed", `fixed ${k}`),
        response(p(3), "disputed", `disputed ${k}`),
      ]),
    });
  const decisions = [
    // Legacy result shape without responses.
    decision(1, a, { rollbackId: R0, repair: repairF, result: repaired(30) }),
    // An active fix the rollback abandoned before any result.
    decision(2, b, { rollbackId: R0, repair: repairF }),
    resolved(1),
    resolved(2),
    resolved(3),
  ];
  const history = [
    other,
    archived("review_code", a, R0),
    archived("review_code", b, R0),
    archived("review_code", c1, R1),
    archived("review_code", c2, R1),
    archived("review_code", c3, R1),
  ];
  // After D4's import: C4 is archived and no review is current.
  const imported = roundState({
    planVersion: 9,
    rollbackId: R1,
    reviewHistory: [...history, archived("review_code", c4, R1)],
    reviewDecisions: [...decisions, resolved(4)],
  });
  // One step earlier: C4 is current and D4 is the active fix.
  const inFlight = roundState({
    planVersion: 9,
    rollbackId: R1,
    codeReview: c4,
    reviewHistory: history,
    reviewDecisions: [
      ...decisions,
      decision(14, c4, { rollbackId: R1, repair: repairF }),
    ],
  });
  return { a, b, c1, c2, c3, c4, p, n1, n2, imported, inFlight };
}

Deno.test("round metrics reproduce the v9 open counts and unresolved repairs", () => {
  const { a, b, c1, c2, c3, c4, p, n1, n2, imported } = v9Fixture();
  const result = rounds(imported);
  equal(result.issueDigest, roundIssue.digest);
  equal(result.planVersion, 9);
  equal(result.rollbackId, R1);

  const { current, issue } = result;
  equal(roundField(current, "openBlocking"), [9, 8, 8, 9]);
  equal(roundField(current, "index"), [0, 1, 2, 3]);
  equal(roundField(current, "commit"), [3, 4, 5, 6].map(commitOf));
  equal(roundField(current, "fingerprint"), [
    fp("review_code", c1),
    fp("review_code", c2),
    fp("review_code", c3),
    fp("review_code", c4),
  ]);
  equal(roundField(current, "scope"), ["full", "delta", "delta", "delta"]);
  equal(roundField(current, "planVersion"), [9, 9, 9, 9]);
  equal(roundField(current, "rollbackId"), [R1, R1, R1, R1]);
  equal(roundField(current, "rollbackIds"), [[R1], [R1], [R1], [R1]]);
  equal(roundField(current, "role"), Array(4).fill("review_code"));
  equal(current.rounds.map((r) => ids(r.firstReported)), [
    ["P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9"],
    [],
    ["N1"],
    ["N2"],
  ]);
  equal(current.rounds[0].firstReported[0], p(1));
  equal(current.rounds[2].firstReported, [n1]);
  equal(current.rounds[3].firstReported, [n2]);
  equal(current.rounds.map((r) => r.noLongerReported), [
    [],
    [p(2)],
    [p(9)],
    [],
  ]);

  for (const view of [current, issue]) {
    const f = trendOf(view, p(1));
    equal(f.unresolvedResponses, 4);
    equal(f.latestUnresolvedRationale, "r4");
    // Addressed and disputed responses are not unresolved.
    equal(trendOf(view, p(2)).unresolvedResponses, 0);
    equal(trendOf(view, p(3)).unresolvedResponses, 0);
    equal(trendOf(view, p(3)).latestUnresolvedRationale, null);
  }
  const f = trendOf(current, p(1));
  equal(f.firstRound, 0);
  equal(f.roundsPresent, [0, 1, 2, 3]);
  equal(trendOf(current, p(2)).roundsPresent, [0]);
  equal(trendOf(current, p(9)).roundsPresent, [0, 1]);
  equal(trendOf(current, n1).firstRound, 2);
  equal(trendOf(current, n1).roundsPresent, [2, 3]);
  equal(current.findings.length, 11);

  // The issue view adds the version 8 round and the abandoned version 9
  // round, and excludes the entry of another issue digest.
  equal(roundField(issue, "fingerprint"), [
    fp("review_code", a),
    fp("review_code", b),
    ...roundField(current, "fingerprint"),
  ]);
  equal(roundField(issue, "openBlocking"), [2, 1, 9, 8, 8, 9]);
  equal(roundField(issue, "scope"), [
    null,
    "full",
    "full",
    "delta",
    "delta",
    "delta",
  ]);
  equal(roundField(issue, "planVersion"), [8, 9, 9, 9, 9, 9]);
  equal(roundField(issue, "rollbackIds"), [[R0], [R0], [R1], [R1], [R1], [R1]]);
  equal(issue.rounds[1].noLongerReported, [
    idOf("review_code", a, "A1"),
    idOf("review_code", a, "A2"),
  ]);
  // Across the rollback the previous code round is B, inside the issue view.
  equal(issue.rounds[2].noLongerReported, [
    idOf("review_code", b, "B1"),
    idOf("review_code", b, "B2"),
  ]);
  equal(issue.rounds[2].firstReported, current.rounds[0].firstReported);
  equal(
    issue.rounds.slice(2),
    current.rounds.map((round) => ({
      ...round,
      index: round.index + 2,
      noLongerReported: round.index === 0
        ? issue.rounds[2].noLongerReported
        : round.noLongerReported,
    })),
  );
  equal(trendOf(issue, idOf("review_code", b, "B1")).roundsPresent, [1]);
  equal(trendOf(issue, p(1)).roundsPresent, [2, 3, 4, 5]);
  // The issue view counts the version 8 legacy result and the abandoned fix
  // as zero, so P1 still has four.
  equal(trendOf(issue, idOf("review_code", a, "A1")).unresolvedResponses, 0);
});

Deno.test("round metrics of the in-flight fourth round skip the active fix", () => {
  const { c4, p, inFlight } = v9Fixture();
  const { current, issue } = rounds(inFlight);
  equal(roundField(current, "openBlocking"), [9, 8, 8, 9]);
  equal(roundField(current, "fingerprint").at(-1), fp("review_code", c4));
  equal(
    roundField(current, "fingerprint").filter((f) =>
      f === fp("review_code", c4)
    ).length,
    1,
  );
  equal(current.rounds[3].rollbackIds, [R1]);
  for (const view of [current, issue]) {
    equal(trendOf(view, p(1)).unresolvedResponses, 3);
    equal(trendOf(view, p(1)).latestUnresolvedRationale, "r3");
  }
  // Archiving the current review leaves the rounds unchanged.
  const archivedState = structuredClone(inFlight);
  archiveReviews(archivedState, "review invalidated");
  delete archivedState.codeReview;
  equal(rounds(archivedState).current.rounds, current.rounds);
});

Deno.test("equal finding IDs in the code and UX roles stay separate", () => {
  const k1 = codeReview(2, 1, [rf("X1"), rf("Y1")], { kind: "full" });
  const u1 = uxReview(2, 1, [rf("X1", "high")], { kind: "full" });
  const codeX = idOf("review_code", k1, "X1");
  const uxX = idOf("review_ux", u1, "X1");
  const k2 = codeReview(2, 2, [{
    ...rf("Y1"),
    origin: idOf("review_code", k1, "Y1"),
  }], delta(1, [codeX]));
  const u2 = uxReview(
    2,
    2,
    [{ ...rf("X1", "high"), origin: uxX }],
    delta(1, [uxX]),
  );
  const state = roundState({
    planVersion: 2,
    rollbackId: R1,
    codeReview: k2,
    uxReview: u2,
    reviewHistory: [
      archived("review_code", k1, R1),
      archived("review_ux", u1, R1),
    ],
    reviewDecisions: [
      decision(1, k1, {
        ux: u1,
        rollbackId: R1,
        repair: [{ role: "review_ux", findingId: "X1" }],
        result: repaired(9, [response(uxX, "unresolved", "UX still open")]),
      }),
    ],
  });
  const { current, issue } = rounds(state);
  equal(roundField(issue, "role"), [
    "review_code",
    "review_ux",
    "review_code",
    "review_ux",
  ]);
  equal(current.rounds, issue.rounds);
  assert(identityKey(codeX) !== identityKey(uxX));
  equal(issue.rounds[0].firstReported, [codeX, idOf("review_code", k1, "Y1")]);
  equal(issue.rounds[1].firstReported, [uxX]);
  // Each role compares with its own previous round.
  equal(issue.rounds[2].noLongerReported, [codeX]);
  equal(issue.rounds[3].noLongerReported, []);
  equal(trendOf(issue, codeX).roundsPresent, [0]);
  equal(trendOf(issue, uxX).roundsPresent, [1, 3]);
  equal(trendOf(issue, codeX).unresolvedResponses, 0);
  equal(trendOf(issue, uxX).unresolvedResponses, 1);
  equal(trendOf(issue, uxX).latestUnresolvedRationale, "UX still open");
  equal(roundField(issue, "openBlocking"), [2, 1, 1, 1]);
});

Deno.test("low follow-up findings are reported but never open blocking", () => {
  const k1 = codeReview(1, 1, [rf("M1"), rf("L1", "low"), rf("H1", "high")], {
    kind: "full",
  });
  const ref = (id: string) => idOf("review_code", k1, id);
  // The delta re-review fixes H1, keeps M1 and omits the deferred follow-up.
  const k2 = codeReview(1, 2, [
    { ...rf("M1"), origin: ref("M1") },
    { ...rf("H1", "high"), origin: ref("H1"), resolution: "Verified fixed" },
  ], delta(1, [ref("M1"), ref("H1")]));
  const state = roundState({
    planVersion: 1,
    codeReview: k2,
    reviewHistory: [archived("review_code", k1)],
  });
  const { current } = rounds(state);
  equal(roundField(current, "openBlocking"), [2, 1]);
  equal(current.rounds[0].firstReported, [ref("M1"), ref("L1"), ref("H1")]);
  // The deferred follow-up is not listed again, so it is no longer reported.
  equal(current.rounds[1].noLongerReported, [ref("L1"), ref("H1")]);
  equal(trendOf(current, ref("L1")).roundsPresent, [0]);
  equal(trendOf(current, ref("M1")).roundsPresent, [0, 1]);
  // A follow-up raised to medium blocks again.
  const raised = structuredClone(state);
  raised.codeReview!.findings.push({
    ...rf("L1", "medium"),
    origin: ref("L1"),
  });
  equal(roundField(rounds(raised).current, "openBlocking"), [2, 2]);
});

Deno.test("legacy states without history, scopes or decision fences", () => {
  const empty = rounds(createState(roundIssue));
  equal(empty, {
    issueDigest: roundIssue.digest,
    planVersion: 0,
    rollbackId: null,
    current: { rounds: [], findings: [] },
    issue: { rounds: [], findings: [] },
  });
  const legacy = codeReview(1, 1, [rf("M1"), rf("L1", "low")]);
  const state = roundState({
    planVersion: 1,
    codeReview: legacy,
    reviewDecisions: [
      decision(1, legacy, {
        repair: [{ role: "review_code", findingId: "M1" }],
      }),
      decision(2, legacy, { result: repaired(2) }),
    ],
  });
  const result = rounds(state);
  equal(result.rollbackId, null);
  equal(result.current, result.issue);
  equal(roundField(result.current, "scope"), [null]);
  equal(roundField(result.current, "rollbackIds"), [[null]]);
  equal(roundField(result.current, "openBlocking"), [1]);
  for (const trend of result.current.findings) {
    equal(trend.unresolvedResponses, 0);
    equal(trend.latestUnresolvedRationale, null);
  }
  // Without a current review there are no rounds.
  equal(rounds(roundState({ planVersion: 1 })).issue.rounds, []);
});

Deno.test("round metrics return copies and leave the state untouched", () => {
  const { imported, inFlight } = v9Fixture();
  for (const state of [imported, inFlight]) {
    const before = canonical(state);
    const result = roundMetrics(state);
    for (const view of [result.current, result.issue]) {
      for (const round of view.rounds) {
        for (const ref of [...round.firstReported, ...round.noLongerReported]) {
          ref.findingId = "mutated";
        }
        round.rollbackIds.push("mutated");
      }
      for (const trend of view.findings) trend.finding.findingId = "mutated";
    }
    equal(canonical(state), before);
  }
});

/**
 * A repair restart restores the selected decision's reviews under a new
 * rollback and appends a replacement decision for them.
 */
Deno.test("reviews restored by a repair restart stay in the current rollback", () => {
  const c = codeReview(3, 1, [rf("G1"), rf("K1", "high")], { kind: "full" });
  const u = uxReview(3, 1, [rf("X1")], { kind: "full" });
  const g = idOf("review_code", c, "G1");
  const repairG = [{ role: "review_code" as const, findingId: "G1" }];
  const d1 = decision(1, c, {
    ux: u,
    rollbackId: R1,
    repair: repairG,
    result: repaired(2, [response(g, "unresolved", "first attempt")]),
  });
  const { result: _, ...unimported } = d1;
  const preImport = roundState({
    planVersion: 3,
    rollbackId: R2,
    codeReview: structuredClone(c),
    uxReview: structuredClone(u),
    reviewHistory: [
      archived("review_code", c, R1),
      archived("review_ux", u, R1),
    ],
    reviewDecisions: [d1, { ...unimported, id: uuid(2), rollbackId: R2 }],
  });

  // (a) Before the replacement decision is imported.
  const a = rounds(preImport);
  equal(roundField(a.issue, "fingerprint"), [
    fp("review_code", c),
    fp("review_ux", u),
  ]);
  equal(roundField(a.issue, "rollbackId"), [R1, R1]);
  equal(roundField(a.issue, "rollbackIds"), [[R1, R2], [R1, R2]]);
  equal(a.current.rounds, a.issue.rounds);
  equal(roundField(a.current, "openBlocking"), [2, 1]);
  equal(a.current.rounds.map((r) => r.firstReported), [
    [g, idOf("review_code", c, "K1")],
    [idOf("review_ux", u, "X1")],
  ]);
  equal(trendOf(a.issue, g).unresolvedResponses, 1);
  equal(trendOf(a.current, g).unresolvedResponses, 0);

  // (b) After the import, which archives the reviews as clearReview does.
  const postImport = structuredClone(preImport);
  postImport.reviewDecisions!.at(-1)!.result = repaired(3, [
    response(g, "unresolved", "second attempt"),
  ]);
  archiveReviews(postImport, "review invalidated");
  delete postImport.codeReview;
  delete postImport.uxReview;
  equal(postImport.reviewHistory!.length, preImport.reviewHistory!.length);
  const b = rounds(postImport);
  equal(b.issue.rounds, a.issue.rounds);
  equal(b.current.rounds, a.current.rounds);
  equal(trendOf(b.current, g).unresolvedResponses, 1);
  equal(trendOf(b.current, g).latestUnresolvedRationale, "second attempt");
  equal(trendOf(b.issue, g).unresolvedResponses, 2);

  // (c) The next round under the new rollback is a full review.
  const nextRound = structuredClone(postImport);
  const c2 = codeReview(3, 3, [rf("G1"), rf("H1")], { kind: "full" });
  nextRound.codeReview = c2;
  const next = rounds(nextRound);
  equal(roundField(next.current, "fingerprint"), [
    fp("review_code", c),
    fp("review_ux", u),
    fp("review_code", c2),
  ]);
  equal(next.current.rounds[2].rollbackIds, [R2]);
  equal(next.current.rounds[2].firstReported, [idOf("review_code", c2, "H1")]);
  equal(next.current.rounds[2].noLongerReported, [
    idOf("review_code", c, "K1"),
  ]);
  equal(trendOf(next.current, g).roundsPresent, [0, 2]);
});
