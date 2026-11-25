/**
 * Plan revision metrics: per plan version of the current requirements
 * generation, the numbers that show whether planning is converging.
 *
 * Pure and read-only. It never calls `planningContext(state)`, which lazily
 * assigns the context, and never mutates or sorts the caller's arrays.
 */
import type { LifecycleState, Plan } from "./lifecycle.ts";
import { canonical } from "./canonical.ts";

type PlanReview = NonNullable<LifecycleState["planReview"]>;
type Severity = PlanReview["findings"][number]["severity"];

export type SeverityCounts = Record<Severity, number>;

export interface StepMetrics {
  id: string;
  /** UTF-16 code units, the JS string length. */
  descriptionLength: number;
  /** Distinct exact file strings in this step. */
  files: number;
}

export interface PlanVersionMetrics {
  version: number;
  /** UTF-8 byte length of canonical(plan) over the whole stored plan. */
  sizeBytes: number;
  /** Distinct exact strings across steps[].files. */
  files: number;
  /** Distinct text before the first '/'; a file without '/' counts as '.'. */
  directories: number;
  /** 0 for legacy plans recorded without checks. */
  checks: number;
  /**
   * Reviewer-reported severities of every finding in the version's latest
   * review; adjudications and resolution text are ignored. Null when unreviewed.
   */
  findingsBySeverity: SeverityCounts | null;
  /**
   * IDs in the version's latest review that no earlier review in the
   * generation reported, in review order. Empty when unreviewed.
   */
  newFindingIds: string[];
  steps: StepMetrics[];
  /**
   * Against the generation's first version; null when that version's
   * denominator is 0.
   */
  ratios: { size: number | null; files: number | null };
}

export interface PlanMetrics {
  generation: number;
  firstVersion: number | null;
  versions: PlanVersionMetrics[];
}

function distinctFiles(plan: Plan): Set<string> {
  return new Set(plan.steps.flatMap((step) => step.files));
}

function topLevel(file: string): string {
  const slash = file.indexOf("/");
  return slash < 0 ? "." : file.slice(0, slash);
}

function severityCounts(review: PlanReview): SeverityCounts {
  const counts: SeverityCounts = { low: 0, medium: 0, high: 0, critical: 0 };
  for (const finding of review.findings) counts[finding.severity] += 1;
  return counts;
}

function ratio(value: number, base: number): number | null {
  return base === 0 ? null : value / base;
}

export function planMetrics(state: LifecycleState): PlanMetrics {
  const generation = state.planningContext?.generation ?? 0;
  // The current plan and review belong to the current generation:
  // refreshIssue deletes them when it starts a new one.
  const entries = (state.planningContext?.history ?? []).filter((entry) =>
    entry.generation === generation
  );

  // One plan per version. Archives can hold an unreviewed copy of the current
  // plan or several reviewed copies of one version; later copies win.
  const plans = new Map<number, Plan>();
  for (const entry of entries) plans.set(entry.plan.version, entry.plan);
  if (state.plan) plans.set(state.plan.version, state.plan);

  // Chronological reviews. Versions only increase, so a stable sort by version
  // keeps history order and tolerates in-place archive replacement.
  const reviews: PlanReview[] = [
    ...entries.flatMap((entry) => entry.review ? [entry.review] : []),
    ...(state.planReview ? [state.planReview] : []),
  ].sort((a, b) => a.planVersion - b.planVersion);

  // Equal reviews of one version count once, at their first occurrence, so a
  // review is never compared with its own archived copy. A version's review
  // is its latest occurrence: the current planReview when one is present,
  // even when it repeats an earlier review that a re-review superseded.
  const listed: { review: PlanReview; key: string }[] = [];
  const latest = new Map<number, number>();
  for (const review of reviews) {
    const key = canonical(review);
    let index = listed.findIndex((item) => item.key === key);
    if (index < 0) index = listed.push({ review, key }) - 1;
    latest.set(review.planVersion, index);
  }

  // Every listed review, including a superseded re-review, makes its IDs
  // earlier for every later review in the generation.
  const seen = new Set<string>();
  const unseen = listed.map(({ review }) => {
    const ids = review.findings.map((finding) => finding.id).filter((id) =>
      !seen.has(id)
    );
    for (const finding of review.findings) seen.add(finding.id);
    return ids;
  });

  const records = [...plans.values()]
    .sort((a, b) => a.version - b.version)
    .map((plan) => {
      const files = distinctFiles(plan);
      const index = latest.get(plan.version);
      const review = index === undefined ? undefined : listed[index].review;
      return {
        version: plan.version,
        sizeBytes: new TextEncoder().encode(canonical(plan)).length,
        files: files.size,
        directories: new Set([...files].map(topLevel)).size,
        checks: plan.checks?.length ?? 0,
        findingsBySeverity: review ? severityCounts(review) : null,
        newFindingIds: index === undefined ? [] : [...unseen[index]],
        steps: plan.steps.map((step) => ({
          id: step.id,
          descriptionLength: step.description.length,
          files: new Set(step.files).size,
        })),
      };
    });

  const first = records[0];
  return {
    generation,
    firstVersion: first?.version ?? null,
    versions: records.map((record) => ({
      ...record,
      ratios: {
        size: ratio(record.sizeBytes, first.sizeBytes),
        files: ratio(record.files, first.files),
      },
    })),
  };
}
