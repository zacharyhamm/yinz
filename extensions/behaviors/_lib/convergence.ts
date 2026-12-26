/**
 * Convergence metrics.
 *
 * - `planMetrics`: per plan version of the current requirements generation,
 *   the numbers that show whether planning is converging.
 * - `roundMetrics`: per implementation review round of the current issue
 *   digest, how open findings moved and how long each finding stayed open.
 *
 * Both are pure and read-only. They never call `planningContext(state)`, which
 * lazily assigns the context, and never mutate or sort the caller's arrays.
 */
import type { z } from "npm:zod@4.6.7";
import {
  implementationReviewFingerprint,
  isFollowUpSeverity,
  type LifecycleState,
  type Plan,
} from "./lifecycle.ts";
import { canonical } from "./canonical.ts";
import { type FindingIdentity, identityKey } from "./review_continuity.ts";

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
  /** 0 for drafts and legacy plans recorded without checks. */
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
  return new Set(plan.steps.flatMap((step) => step.files ?? []));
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

/** The lifecycle's finding identity, as repair responses and follow-ups use. */
export type FindingRef = z.infer<typeof FindingIdentity>;
export type ReviewRoleName = "review_code" | "review_ux";

export interface RoundRecord {
  /** Position within the view. */
  index: number;
  role: ReviewRoleName;
  commit: string;
  /** The plan version the review judged. */
  planVersion: number;
  /**
   * `rollbackIds[0]`: the rollback recorded with the round's first archived
   * copy, or the current rollback for a review that was never archived.
   */
  rollbackId: string | null;
  /**
   * Every rollback the round belongs to, in first-seen order: its archived
   * copies' rollbacks, the current rollback while the review is current, and
   * the rollbacks of decisions that recorded the review. A review restored by
   * a repair restart therefore belongs to both the old and the new rollback.
   * Null stands for a record without a rollback.
   */
  rollbackIds: (string | null)[];
  /** The review fingerprint findings without an origin are identified by. */
  fingerprint: string;
  /** Null for legacy reviews recorded without a scope. */
  scope: "full" | "delta" | null;
  /**
   * Findings without a resolution above follow-up severity (medium, high and
   * critical). User-ignored findings stay unresolved and count.
   */
  openBlocking: number;
  /**
   * Reported identities (findings without a resolution, at any severity) that
   * no earlier round of the view reported, in finding order.
   */
  firstReported: FindingRef[];
  /**
   * Identities the previous round of the same role in this view reported and
   * this round does not, in that round's order. Empty for a role's first
   * round in the view. In the issue view the previous round can precede a
   * rollback. A low finding deferred as a follow-up is not listed again by a
   * delta re-review, so it appears here although it stays unresolved.
   */
  noLongerReported: FindingRef[];
}

export interface FindingTrend {
  finding: FindingRef;
  /** View index of the first round that reported the identity. */
  firstRound: number;
  /** View indices of every round that reported the identity. */
  roundsPresent: number[];
  /**
   * Repair responses with status `unresolved` for this identity, over the
   * view's decisions. Decisions without a result or responses count zero.
   */
  unresolvedResponses: number;
  /** Rationale of the last such response in decision order. */
  latestUnresolvedRationale: string | null;
}

export interface RoundView {
  rounds: RoundRecord[];
  /** One entry per identity reported in the view, in first-report order. */
  findings: FindingTrend[];
}

export interface RoundMetrics {
  issueDigest: string;
  /** The latest plan version, `state.planVersion`. */
  planVersion: number;
  rollbackId: string | null;
  /**
   * Rounds that judged the current plan version and belong to the current
   * rollback; responses from decisions of that plan version and rollback.
   */
  current: RoundView;
  /** Every round and decision of the current issue digest. */
  issue: RoundView;
}

type ImplementationReview = NonNullable<
  LifecycleState["codeReview"] | LifecycleState["uxReview"]
>;
type Decision = NonNullable<LifecycleState["reviewDecisions"]>[number];

interface WalkEntry {
  role: ReviewRoleName;
  fingerprint: string;
  review: ImplementationReview;
  rollbackId: string | null;
  current: boolean;
}

interface Round {
  role: ReviewRoleName;
  fingerprint: string;
  review: ImplementationReview;
  /** Identity of each finding of `review`, by position. */
  refs: FindingRef[];
  rollbackIds: (string | null)[];
}

/**
 * The walk priorImplementationFindings performs: history of the current
 * digest in array order, then the current code and UX reviews.
 */
function reviewWalk(state: LifecycleState): WalkEntry[] {
  const walk: WalkEntry[] = [];
  for (const entry of state.reviewHistory ?? []) {
    if (entry.issueDigest !== state.issue.digest) continue;
    walk.push({
      role: entry.role,
      fingerprint: entry.fingerprint,
      review: entry.review,
      rollbackId: entry.rollbackId ?? null,
      current: false,
    });
  }
  for (const role of ["review_code", "review_ux"] as const) {
    const review = role === "review_code" ? state.codeReview : state.uxReview;
    if (!review) continue;
    walk.push({
      role,
      fingerprint: implementationReviewFingerprint(state, role, review),
      review,
      rollbackId: state.rollbackId ?? null,
      current: true,
    });
  }
  return walk;
}

/**
 * Mirrors priorImplementationFindings' identity rule (lifecycle.ts): origin,
 * else the first record of the same role whose latest finding ID matches,
 * else the finding in this review. A unit test guards against drift.
 */
function resolveIdentities(
  state: LifecycleState,
  walk: WalkEntry[],
): FindingRef[][] {
  const records = new Map<string, { ref: FindingRef; findingId: string }>();
  return walk.map((entry) =>
    entry.review.findings.map((finding) => {
      let earlier: FindingRef | undefined;
      for (const record of records.values()) {
        if (record.ref.role === entry.role && record.findingId === finding.id) {
          earlier = record.ref;
          break;
        }
      }
      const ref = finding.origin ?? earlier ?? {
        issue: `${state.issue.workspace}/${state.issue.itemId}`,
        role: entry.role,
        reviewFingerprint: entry.fingerprint,
        findingId: finding.id,
      };
      records.set(identityKey(ref), { ref, findingId: finding.id });
      return ref;
    })
  );
}

const roundKey = (role: ReviewRoleName, fingerprint: string) =>
  JSON.stringify([role, fingerprint]);

function addOnce<T>(values: T[], value: T): void {
  if (!values.includes(value)) values.push(value);
}

/**
 * One round per (role, fingerprint), at its first occurrence in the walk. A
 * review restored by a repair restart duplicates the archived tail of history
 * and later archives are skipped by archiveReviews, so the position is stable.
 */
function buildRounds(state: LifecycleState): Round[] {
  const walk = reviewWalk(state);
  const identities = resolveIdentities(state, walk);
  const rounds = new Map<string, Round>();
  walk.forEach((entry, i) => {
    const key = roundKey(entry.role, entry.fingerprint);
    const round = rounds.get(key);
    if (round) addOnce(round.rollbackIds, entry.rollbackId);
    else {
      rounds.set(key, {
        role: entry.role,
        fingerprint: entry.fingerprint,
        review: entry.review,
        refs: identities[i],
        rollbackIds: [entry.rollbackId],
      });
    }
  });
  for (const decision of state.reviewDecisions ?? []) {
    for (const role of ["review_code", "review_ux"] as const) {
      const recorded = role === "review_code"
        ? decision.codeReview
        : decision.uxReview;
      if (!recorded) continue;
      const round = rounds.get(
        roundKey(role, implementationReviewFingerprint(state, role, recorded)),
      );
      if (round) addOnce(round.rollbackIds, decision.rollbackId ?? null);
    }
  }
  return [...rounds.values()];
}

const copyRef = (ref: FindingRef): FindingRef => ({ ...ref });

function roundView(rounds: Round[], decisions: Decision[]): RoundView {
  const records: RoundRecord[] = [];
  const trends = new Map<string, FindingTrend>();
  const previous = new Map<ReviewRoleName, Map<string, FindingRef>>();
  rounds.forEach((round, index) => {
    const reported = new Map<string, FindingRef>();
    round.review.findings.forEach((finding, i) => {
      if (finding.resolution) return;
      const ref = round.refs[i];
      const key = identityKey(ref);
      if (!reported.has(key)) reported.set(key, ref);
    });
    const firstReported: FindingRef[] = [];
    for (const [key, ref] of reported) {
      const trend = trends.get(key);
      if (trend) trend.roundsPresent.push(index);
      else {
        firstReported.push(copyRef(ref));
        trends.set(key, {
          finding: copyRef(ref),
          firstRound: index,
          roundsPresent: [index],
          unresolvedResponses: 0,
          latestUnresolvedRationale: null,
        });
      }
    }
    const before = previous.get(round.role);
    const noLongerReported = before
      ? [...before].filter(([key]) => !reported.has(key)).map(([, ref]) =>
        copyRef(ref)
      )
      : [];
    previous.set(round.role, reported);
    records.push({
      index,
      role: round.role,
      commit: round.review.commit,
      planVersion: round.review.planVersion,
      rollbackId: round.rollbackIds[0],
      rollbackIds: [...round.rollbackIds],
      fingerprint: round.fingerprint,
      scope: round.review.scope?.kind ?? null,
      openBlocking: round.review.findings.filter((finding) =>
        !finding.resolution && !isFollowUpSeverity(finding.severity)
      ).length,
      firstReported,
      noLongerReported,
    });
  });
  for (const decision of decisions) {
    for (const response of decision.result?.responses ?? []) {
      if (response.status !== "unresolved") continue;
      const trend = trends.get(identityKey(response.finding));
      if (!trend) continue;
      trend.unresolvedResponses += 1;
      trend.latestUnresolvedRationale = response.rationale;
    }
  }
  return { rounds: records, findings: [...trends.values()] };
}

/**
 * Implementation review rounds of the current issue digest: reviewHistory in
 * array order, then the current code review, then the current UX review, with
 * findings identified as priorImplementationFindings identifies them.
 */
export function roundMetrics(state: LifecycleState): RoundMetrics {
  const rollbackId = state.rollbackId ?? null;
  const rounds = buildRounds(state);
  const decisions = state.reviewDecisions ?? [];
  return {
    issueDigest: state.issue.digest,
    planVersion: state.planVersion,
    rollbackId,
    current: roundView(
      rounds.filter((round) =>
        round.review.planVersion === state.planVersion &&
        round.rollbackIds.includes(rollbackId)
      ),
      decisions.filter((decision) =>
        decision.planVersion === state.planVersion &&
        (decision.rollbackId ?? null) === rollbackId
      ),
    ),
    issue: roundView(rounds, decisions),
  };
}
