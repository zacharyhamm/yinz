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
   * review, including findings it retains with a resolution; adjudications
   * are ignored. Null when unreviewed.
   */
  findingsBySeverity: SeverityCounts | null;
  /**
   * As findingsBySeverity, counting only findings the reviewer left without a
   * resolution, the same filter as blockingPlanFindings. A reviewer may carry
   * verified-fixed findings forward, so this is the count that falls as
   * planning converges. Null when unreviewed.
   */
  openFindingsBySeverity: SeverityCounts | null;
  /**
   * IDs in the version's latest review that no review of an earlier version
   * in the generation reported, in review order. Re-reviews of the same
   * version never hide each other's IDs. Empty when unreviewed.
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

function severityCounts(findings: PlanReview["findings"]): SeverityCounts {
  const counts: SeverityCounts = { low: 0, medium: 0, high: 0, critical: 0 };
  for (const finding of findings) counts[finding.severity] += 1;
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

  // Reviews per version in chronological order. Versions only increase, so a
  // stable sort by version keeps history order and tolerates in-place archive
  // replacement. A version's review is its last one: the current planReview
  // when present, even when it repeats a review that a re-review superseded.
  const reviews = new Map<number, PlanReview[]>();
  for (
    const review of [
      ...entries.flatMap((entry) => entry.review ? [entry.review] : []),
      ...(state.planReview ? [state.planReview] : []),
    ].sort((a, b) => a.planVersion - b.planVersion)
  ) {
    reviews.set(review.planVersion, [
      ...(reviews.get(review.planVersion) ?? []),
      review,
    ]);
  }

  // A version's new IDs are those of its latest review that no review of a
  // lower version reported. Every review of a version, including a superseded
  // re-review, makes its IDs earlier for higher versions only, so a re-review
  // that keeps an ID never hides it from its own version.
  const latest = new Map<number, { review: PlanReview; newIds: string[] }>();
  const seen = new Set<string>();
  for (const [version, versionReviews] of reviews) {
    const review = versionReviews[versionReviews.length - 1];
    latest.set(version, {
      review,
      newIds: review.findings.map((finding) => finding.id).filter((id) =>
        !seen.has(id)
      ),
    });
    for (const { findings } of versionReviews) {
      for (const finding of findings) seen.add(finding.id);
    }
  }

  const records = [...plans.values()]
    .sort((a, b) => a.version - b.version)
    .map((plan) => {
      const files = distinctFiles(plan);
      const reviewed = latest.get(plan.version);
      return {
        version: plan.version,
        sizeBytes: new TextEncoder().encode(canonical(plan)).length,
        files: files.size,
        directories: new Set([...files].map(topLevel)).size,
        checks: plan.checks?.length ?? 0,
        findingsBySeverity: reviewed
          ? severityCounts(reviewed.review.findings)
          : null,
        openFindingsBySeverity: reviewed
          ? severityCounts(
            reviewed.review.findings.filter((finding) => !finding.resolution),
          )
          : null,
        newFindingIds: reviewed ? [...reviewed.newIds] : [],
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
