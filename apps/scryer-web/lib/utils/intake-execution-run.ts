export type RunState =
  | "COPYING"
  | "APPROVED"
  | "INTERRUPTED"
  | "QUEUED"
  | "RUNNING"
  | "PAUSED"
  | "RECONCILING"
  | "DONE"
  | "PARTIAL"
  | "FAILED"
  | "CANCELLED";

export type ExecutionRun = {
  id: string;
  originalExecutionId: string | null;
  state: RunState;
  version: number;
  effectCount: number;
  reason: string | null;
  createdAt: string;
};

export type EffectState =
  | "PENDING"
  | "PREPARED"
  | "ARMED"
  | "SENT_UNPROVED"
  | "DRIVE_CONFIRMED"
  | "NOT_APPLIED"
  | "SKIPPED"
  | "DIVERGED";

type Evidence = { path: string };

export type ExecutionEffect = {
  sequence: number;
  groupId: string;
  state: EffectState;
  createsFolder: boolean;
  before: Evidence;
  after: Evidence | null;
  destinationPath: string | null;
  reason: string | null;
  undoneByExecutionId: string | null;
};

export type UndoEffect = {
  sequence: number;
  origin: Evidence;
  archived: Evidence | null;
  reason: string | null;
  undoneByExecutionId: string | null;
};

export type ExecutionControl =
  "start" | "pause" | "resume" | "cancel" | "close" | "undo";

export function executionControls({
  state,
  reason,
  originalExecutionId,
}: Pick<
  ExecutionRun,
  "state" | "reason" | "originalExecutionId"
>): ExecutionControl[] {
  switch (state) {
    case "COPYING":
      return originalExecutionId ? ["cancel"] : [];
    case "APPROVED":
      return reason === "INTAKE_EXEC_RESTORED"
        ? ["cancel"]
        : ["start", "cancel"];
    case "QUEUED":
    case "RUNNING":
      return ["pause", "cancel"];
    case "RECONCILING":
      if (reason === "INTAKE_EXEC_CANCEL_REQUESTED") return [];
      return reason === "INTAKE_EXEC_PAUSE_REQUESTED"
        ? ["cancel"]
        : ["pause", "cancel"];
    case "PAUSED": {
      if (reason === "INTAKE_EXEC_RESTORED") return ["cancel"];
      const controls: ExecutionControl[] =
        reason === "INTAKE_EXEC_EFFECT_DIVERGED"
          ? ["close"]
          : ["resume", "cancel"];
      if (!originalExecutionId) controls.push("undo");
      return controls;
    }
    case "DONE":
    case "PARTIAL":
    case "CANCELLED":
      return originalExecutionId ? [] : ["undo"];
    default:
      return [];
  }
}

export function shouldPollRun(state?: RunState, visible = true) {
  return (
    visible &&
    (state === "COPYING" ||
      state === "QUEUED" ||
      state === "RUNNING" ||
      state === "RECONCILING")
  );
}

export function executionPageCounts(
  items: readonly Pick<ExecutionEffect, "state">[],
) {
  const counts = new Map<EffectState, number>();
  for (const { state } of items)
    counts.set(state, (counts.get(state) ?? 0) + 1);
  return counts;
}

export function executionLocations(
  effect: Pick<
    ExecutionEffect,
    "before" | "after" | "destinationPath" | "createsFolder"
  >,
) {
  if (effect.createsFolder) {
    return {
      before: null,
      beforeMissing: true,
      after: effect.after?.path ?? effect.destinationPath ?? effect.before.path,
      proven: effect.after !== null,
    };
  }
  return {
    before: effect.before.path,
    after: effect.after?.path ?? effect.destinationPath,
    proven: effect.after !== null,
  };
}

export function undoLocations(effect: Pick<UndoEffect, "origin" | "archived">) {
  return {
    before: effect.archived?.path ?? null,
    after: effect.origin.path,
    proven: false,
  };
}

type RequestScope = readonly (string | number | null)[];

export function createExecutionAttempts(newId: () => string) {
  const ids = new Map<string, string>();
  return {
    idFor(scope: RequestScope) {
      const key = JSON.stringify(scope);
      const existing = ids.get(key);
      if (existing) return existing;
      const requestId = newId();
      ids.set(key, requestId);
      return requestId;
    },
    clear(scope: RequestScope) {
      ids.delete(JSON.stringify(scope));
    },
  };
}
