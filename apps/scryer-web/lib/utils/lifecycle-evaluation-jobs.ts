import {
  activityJobRunEnded,
  normalizeActivityJobRun,
  type ActivityJobRun,
} from "./activity-jobs.ts";

/** The counts a finished evaluation stored as its result. */
export type LifecycleEvaluationResult = {
  evaluated: number;
  matched: number;
  /** Candidates opened for the first time. */
  opened: number;
  /** Candidates closed as canceled, superseded or excluded. */
  closed: number;
  held: number;
  errors: number;
  rulesFailed: number;
};

/** One background evaluation an operator asked for. */
export type LifecycleEvaluationJob = ActivityJobRun & {
  /** The rule it evaluates; null when it evaluates every rule. */
  ruleSetId: string | null;
  /** Null while it runs, and until its stored result was read. */
  result: LifecycleEvaluationResult | null;
};

export const LIFECYCLE_EVALUATION_JOB_KEY = "LIFECYCLE_RULE_EVALUATION";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function evaluationResult(value: unknown): LifecycleEvaluationResult | null {
  if (!isRecord(value)) return null;
  const count = (key: string) => {
    const number = value[key];
    return typeof number === "number" && Number.isFinite(number) ? number : 0;
  };
  return {
    evaluated: count("titlesEvaluated"),
    matched: count("candidatesMatched"),
    opened: count("candidatesCreated"),
    closed:
      count("candidatesCanceled") +
      count("candidatesSuperseded") +
      count("candidatesExcluded"),
    held: count("candidatesHeld"),
    errors: count("subjectErrors"),
    rulesFailed: count("rulesFailed"),
  };
}

/**
 * The evaluation behind a job run, or null for any other run. The scheduled
 * run of the same job only keeps request leases, so it is left out.
 */
export function lifecycleEvaluationJob(
  value: unknown,
): LifecycleEvaluationJob | null {
  const run = normalizeActivityJobRun(value);
  if (
    run === null ||
    !isRecord(value) ||
    run.jobKey !== LIFECYCLE_EVALUATION_JOB_KEY ||
    // The raw value: a source this client does not know reads as manual.
    value.triggerSource !== "MANUAL"
  ) {
    return null;
  }
  return {
    ...run,
    ruleSetId:
      typeof value.triggerRefId === "string" ? value.triggerRefId : null,
    result: evaluationResult(value.summaryJson),
  };
}

/** Of two snapshots of one run, the later one. */
function laterSnapshot(
  known: LifecycleEvaluationJob,
  incoming: LifecycleEvaluationJob,
): LifecycleEvaluationJob {
  const knownEnded = activityJobRunEnded(known);
  if (knownEnded !== activityJobRunEnded(incoming)) {
    return knownEnded ? known : incoming;
  }
  if (knownEnded) {
    // An event says that the run ended; the read after it adds the result.
    return {
      ...incoming,
      result: incoming.result ?? known.result,
      errorText: incoming.errorText ?? known.errorText,
    };
  }
  // A cancel holds until the run ends, and a run never counts backwards.
  const stale =
    (known.status === "CANCELLING" && incoming.status !== "CANCELLING") ||
    (known.status === incoming.status &&
      (known.progress.done ?? 0) > (incoming.progress.done ?? 0));
  return stale ? known : incoming;
}

/** Fold snapshots into the known evaluations, newest first. */
export function mergeLifecycleEvaluationJobs(
  known: readonly LifecycleEvaluationJob[],
  incoming: readonly LifecycleEvaluationJob[],
  limit: number,
): LifecycleEvaluationJob[] {
  const byId = new Map(known.map((job) => [job.id, job]));
  for (const job of incoming) {
    const current = byId.get(job.id);
    byId.set(job.id, current ? laterSnapshot(current, job) : job);
  }
  return [...byId.values()]
    .sort((left, right) => right.startedAt.localeCompare(left.startedAt))
    .slice(0, limit);
}

/** Whether a run that was active before has now ended. */
export function lifecycleEvaluationEnded(
  before: readonly LifecycleEvaluationJob[],
  after: readonly LifecycleEvaluationJob[],
): boolean {
  const active = new Set(
    before.filter((job) => !activityJobRunEnded(job)).map((job) => job.id),
  );
  return after.some((job) => active.has(job.id) && activityJobRunEnded(job));
}

/**
 * What the runs pane shows for its chosen scope: every evaluation in progress
 * that covers it, or else the last one that ended. `ruleSetId` is null when
 * every rule is chosen.
 */
export function shownLifecycleEvaluationJobs(
  jobs: readonly LifecycleEvaluationJob[],
  ruleSetId: string | null,
): LifecycleEvaluationJob[] {
  const covering = jobs.filter(
    (job) =>
      ruleSetId === null ||
      job.ruleSetId === null ||
      job.ruleSetId === ruleSetId,
  );
  const active = covering.filter((job) => !activityJobRunEnded(job));
  return active.length > 0 ? active : covering.slice(0, 1);
}

/** Whether exactly this evaluation is in progress, so asking starts nothing. */
export function lifecycleEvaluationActive(
  jobs: readonly LifecycleEvaluationJob[],
  ruleSetId: string | null,
): boolean {
  return jobs.some(
    (job) => job.ruleSetId === ruleSetId && !activityJobRunEnded(job),
  );
}
