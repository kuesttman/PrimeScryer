import type { Translate } from "@/components/root/types";
import type { JobRunStatus } from "@/lib/types";
import {
  JOB_RUN_STATUS_KEYS,
  normalizeActivityJobRun,
  activityJobRunEnded,
  type ActivityJobRun,
  type JobRunControl,
} from "./activity-jobs.ts";
import { progressRateText } from "./job-progress.ts";

export type WorkItem = {
  name: string;
  result: "OK" | "SKIPPED" | "FAILED";
  before: string | null;
  after: string | null;
  errorCode: string | null;
};

export type OperationPayload = {
  id: string;
  jobKey: string;
  status: JobRunStatus;
  progress: {
    done: number | string | null;
    total: number | string | null;
    unit: string | null;
    rate?: number | null;
  };
  externalWork: {
    failed: number | string;
    message: string | null;
    items: WorkItem[];
    noSignal?: boolean;
    lastReportAt?: string;
    timeoutMinutes?: number;
    pauseReason?: "OPERATOR" | "SCHEDULE" | "DRIVE_QUOTA" | null;
  } | null;
};

export type OperationRun = ActivityJobRun & {
  rate: number | null;
  externalWork: OperationPayload["externalWork"];
};

export function operationRun(payload: OperationPayload): OperationRun | null {
  const run = normalizeActivityJobRun(payload);
  return (
    run && {
      ...run,
      rate: payload.progress.rate ?? null,
      externalWork: payload.externalWork,
    }
  );
}

export type OperationGroup = "running" | "paused" | "problem";
export function operationGroup(run: OperationRun): OperationGroup | null {
  if (activityJobRunEnded(run)) return null;
  if (run.externalWork?.noSignal || run.errorText) return "problem";
  if (run.status === "PAUSED") return "paused";
  if (run.status === "QUEUED" || run.status === "CANCELLING") return null;
  return "running";
}

export function groupOperations(runs: OperationRun[]) {
  const groups: Record<OperationGroup, OperationRun[]> = {
    running: [],
    paused: [],
    problem: [],
  };
  for (const run of runs) {
    const group = operationGroup(run);
    if (group) groups[group].push(run);
  }
  return groups;
}

export const externalCommands = {
  pause: "PAUSE",
  resume: "RESUME",
  cancel: "STOP",
} as const satisfies Record<JobRunControl, string>;

// Speed and finish time only mean something while the worker advances.
export function operationMoving(run: OperationRun): boolean {
  return (
    !run.externalWork?.noSignal &&
    !["QUEUED", "PAUSED", "CANCELLING"].includes(run.status)
  );
}

export function operationRate(run: OperationRun, t: Translate): string | null {
  if (
    run.rate === null ||
    !Number.isFinite(run.rate) ||
    run.rate < 0 ||
    !operationMoving(run)
  )
    return null;
  return progressRateText(run.rate, run.progress.unit, t);
}

// A silent worker cannot send its own timeout event. Recheck with the
// server once at the first reporting deadline, not on a polling interval.
export function nextSignalCheck(runs: OperationRun[]): number | null {
  let next = Infinity;
  for (const { externalWork: work } of runs) {
    if (!work?.lastReportAt || !work.timeoutMinutes || work.noSignal) continue;
    const at = Date.parse(work.lastReportAt) + work.timeoutMinutes * 60000;
    if (Number.isFinite(at)) next = Math.min(next, at);
  }
  return next === Infinity ? null : next;
}

export function applyOperationEvent(
  runs: Map<string, OperationRun>,
  run: OperationRun,
) {
  if (activityJobRunEnded(run)) runs.delete(run.id);
  else runs.set(run.id, run);
}

export const RESULT_STATUSES = [
  "FAILED",
  "WARNING",
  "COMPLETED",
  "CANCELLED",
] as const;
export type ResultFilter = (typeof RESULT_STATUSES)[number] | "ALL";
export type OperationCursor = Pick<OperationRun, "id" | "startedAt">;

export function operationStatusKey(status: JobRunStatus) {
  return status === "CANCELLING"
    ? "operations.stopping"
    : JOB_RUN_STATUS_KEYS[status];
}
