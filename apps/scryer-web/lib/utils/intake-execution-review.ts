import {
  graphQlErrorExtension,
  hasGraphQlErrorCode,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";
import { intakeReasonKey } from "./intake-refusal-keys.ts";

export type ExecutionAction = "ARCHIVE_IDENTICAL" | "PUBLISH" | "KEEP";
export type ExecutionPreview = {
  id: string;
  selectionVersion: number;
  state: "BUILDING" | "READY" | "SEALED" | "STALE" | "FAILED";
  reason: string | null;
  expiresAt: string;
  selectionTotals: {
    fileCount: number;
    folderCount: number;
    totalBytes: number | null;
  } | null;
};
export type ExecutionGroup = {
  id: string;
  label: string;
  eligible: boolean;
  selected: boolean;
};
export type ExecutionItem = {
  id: string;
  sourcePath: string;
  action: ExecutionAction;
  destinationPath: string | null;
  proposedDestination: { driveFolderId: string } | null;
  folders: { name: string; id: string | null }[];
  survivorPath: string | null;
  proposedSurvivor: { path: string } | null;
  reason: string | null;
};
export type ExecutionSelection = { groupId?: string; selected: boolean };

export function executionReviewState(
  preview: ExecutionPreview | null,
  now: number,
  empty = false,
) {
  if (!preview) return "idle";
  if (Date.parse(preview.expiresAt) <= now) return "expired";
  return empty && preview.state === "READY" ? "empty" : preview.state;
}

type ExecutionReviewState = ReturnType<typeof executionReviewState> | "blocked";

export function executionStatusKey(state: ExecutionReviewState) {
  return {
    idle: null,
    BUILDING: "intake.execution.preparing",
    READY: "label.ready",
    SEALED: "requests.status.approved",
    STALE: "intake.execution.stale",
    FAILED: "intake.execution.failed",
    empty: "intake.execution.empty",
    expired: "intake.execution.expired",
    blocked: null,
  }[state];
}

export function executionReviewButtonKey(
  state: ExecutionReviewState,
  hasPreview: boolean,
) {
  if (state === "BUILDING") return null;
  if (state === "blocked") return "label.retry";
  return hasPreview ? "intake.execution.rebuild" : "intake.execution.review";
}

export function executionErrorState(error: unknown) {
  if (
    hasGraphQlErrorCode(error, "UNAUTHORIZED") ||
    hasGraphQlErrorCode(error, "AUTHENTICATION_REQUIRED") ||
    hasGraphQlErrorCode(error, "REAUTHENTICATION_REQUIRED")
  ) {
    return "blocked";
  }
  switch (graphQlErrorExtension(error, "VALIDATION_ERROR", "reason")) {
    case "INTAKE_PLAN_ROUTE":
    case "INTAKE_BATCH_NOT_FOUND":
      return "blocked";
    case "INTAKE_EXEC_REVIEW_NOT_FOUND":
      return "expired";
    case "INTAKE_EXEC_REVIEW_STALE":
      return "STALE";
    case "INTAKE_EXEC_SELECTION_STALE":
      return "conflict";
    default:
      return null;
  }
}

export function shouldPollExecution(
  preview: ExecutionPreview,
  now: number,
  error?: unknown,
) {
  return (
    executionErrorState(error) === null &&
    executionReviewState(preview, now) === "BUILDING"
  );
}

export function executionSelectionVariables(
  preview: ExecutionPreview,
  selection: ExecutionSelection,
) {
  return {
    previewId: preview.id,
    expectedSelectionVersion: preview.selectionVersion,
    ...(selection.groupId
      ? { groupIds: [selection.groupId] }
      : { allEligible: true }),
    selected: selection.selected,
  };
}

export function applyExecutionSelection(
  groups: ExecutionGroup[],
  selection: ExecutionSelection,
) {
  return groups.map((group) =>
    group.eligible && (!selection.groupId || group.id === selection.groupId)
      ? { ...group, selected: selection.selected }
      : group,
  );
}

export function executionItemReason(
  action: ExecutionAction,
  reason: string | null,
) {
  return {
    blocked: action !== "KEEP" && reason !== null,
    key: reason ? intakeReasonKey(reason) : undefined,
  };
}

export function executionSurvivorLocation(
  item: Pick<ExecutionItem, "survivorPath" | "proposedSurvivor">,
  sourceDrive?: string,
) {
  if (item.survivorPath) {
    return {
      label: "intake.execution.survivor",
      path: item.survivorPath,
      root: sourceDrive,
    };
  }
  return item.proposedSurvivor?.path
    ? {
        label: "intake.execution.unverifiedSurvivor",
        path: item.proposedSurvivor.path,
      }
    : null;
}

export function executionErrorMessage(
  error: unknown,
  t: ErrorTranslate,
  fallbackKey = "status.failedToLoad",
) {
  const reason = graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  const key = reason && intakeReasonKey(reason);
  return key ? t(key) : userFacingGraphQlErrorMessage(error, t(fallbackKey), t);
}
