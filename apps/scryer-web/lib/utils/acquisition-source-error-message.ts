import {
  graphQlErrorExtension,
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";

import type { AcquisitionSourceTestStatus } from "../graphql/acquisition-sources.ts";
import type { DecisionTagSymbol, DecisionTagTone } from "./decision-tags.ts";

export const ACQUISITION_SOURCE_TEST_TAGS = {
  REACHABLE: {
    key: "acquisitionSources.testReachable",
    tone: "positive",
    symbol: "link",
  },
  CREDENTIAL_REJECTED: {
    key: "acquisitionSources.testCredentialRejected",
    tone: "negative",
    symbol: "block",
  },
  UNREACHABLE: {
    key: "acquisitionSources.testUnreachable",
    tone: "warning",
    symbol: "alert",
  },
  INVALID_RESPONSE: {
    key: "acquisitionSources.testInvalidResponse",
    tone: "warning",
    symbol: "question",
  },
  RATE_LIMITED: {
    key: "acquisitionSources.testRateLimited",
    tone: "warning",
    symbol: "dash",
  },
} as const satisfies Record<
  AcquisitionSourceTestStatus,
  {
    key: string;
    tone: DecisionTagTone;
    symbol: DecisionTagSymbol;
  }
>;

export const ACQUISITION_SOURCE_REFUSAL_KEYS: Readonly<Record<string, string>> =
  {
    ACQUISITION_SOURCE_NOT_FOUND: "error.reason.ACQUISITION_SOURCE_NOT_FOUND",
    ACQUISITION_SOURCE_INDEXER_MISSING:
      "error.reason.ACQUISITION_SOURCE_INDEXER_MISSING",
    ACQUISITION_SOURCE_INDEXER_UNSUPPORTED:
      "error.reason.ACQUISITION_SOURCE_INDEXER_UNSUPPORTED",
    ACQUISITION_SOURCE_INDEXER_EDIT_BLOCKED:
      "error.reason.ACQUISITION_SOURCE_INDEXER_EDIT_BLOCKED",
    ACQUISITION_SOURCE_ALREADY_LINKED:
      "error.reason.ACQUISITION_SOURCE_ALREADY_LINKED",
    ACQUISITION_SOURCE_STALE: "error.reason.ACQUISITION_SOURCE_STALE",
    ACQUISITION_SOURCE_INVALID_LIMITS:
      "error.reason.ACQUISITION_SOURCE_INVALID_LIMITS",
    ACQUISITION_SOURCE_INVALID_ORDER:
      "error.reason.ACQUISITION_SOURCE_INVALID_ORDER",
    ACQUISITION_SOURCE_TEST_IN_PROGRESS:
      "error.reason.ACQUISITION_SOURCE_TEST_IN_PROGRESS",
    ACQUISITION_SOURCE_TEST_DEADLINE:
      "error.reason.ACQUISITION_SOURCE_TEST_DEADLINE",
    ACQUISITION_SOURCE_INVALID_CONFIGURATION:
      "error.reason.ACQUISITION_SOURCE_INVALID_CONFIGURATION",
  };

export function acquisitionSourceReasonKey(reason: string): string | undefined {
  return Object.hasOwn(ACQUISITION_SOURCE_REFUSAL_KEYS, reason)
    ? ACQUISITION_SOURCE_REFUSAL_KEYS[reason]
    : undefined;
}

export function acquisitionSourceRefusalKey(error: unknown): string | null {
  const validation = graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  if (validation && validation !== "ACQUISITION_SOURCE_NOT_FOUND") {
    return acquisitionSourceReasonKey(validation) ?? null;
  }
  return hasGraphQlErrorReason(
    error,
    "ACQUISITION_SOURCE_NOT_FOUND",
    "NOT_FOUND",
  )
    ? ACQUISITION_SOURCE_REFUSAL_KEYS.ACQUISITION_SOURCE_NOT_FOUND
    : null;
}

export function isSourceRevisionConflict(error: unknown): boolean {
  return hasGraphQlErrorReason(
    error,
    "ACQUISITION_SOURCE_STALE",
    "VALIDATION_ERROR",
  );
}

export function acquisitionSourceErrorMessage(
  error: unknown,
  fallback: string,
  t: ErrorTranslate,
): string {
  const key = acquisitionSourceRefusalKey(error);
  return key ? t(key) : userFacingGraphQlErrorMessage(error, fallback, t);
}
