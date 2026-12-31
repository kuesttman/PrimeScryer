import type { Translate } from "@/components/root/types";
import {
  graphQlErrorExtension,
  userFacingGraphQlErrorMessage,
} from "../graphql/error-message.ts";

/**
 * The server names why it refused a catalog sources request: the error's
 * `extensions.code` says what kind of failure it is and `extensions.reason`
 * the condition, beside the English sentence
 * (`crates/scryer-application/src/catalog_sources/refusal.rs`). Almost every
 * code travels as a `VALIDATION_ERROR`; the ones listed in
 * `CATALOG_SOURCE_REASON_ERROR_CODES` travel under another error code, and a
 * reason is only read under the error code it travels with.
 * The same codes are stored as the reason of a failed sync
 * (`lastSyncReason`) and of a failed snapshot (`failureReason`). Each code
 * listed here is said in the viewer's language; any other failure, with or
 * without a code, shows the server's sentence.
 *
 * Some codes are left out on purpose. The entry rejection counts
 * (CATALOG_SOURCE_ENTRY_*), the comparison verdict reasons
 * (CATALOG_SOURCE_COMPARE_*) and the candidate evidence
 * (CATALOG_SOURCE_EVIDENCE_*) describe the list and the comparison, never a
 * refused request or a failed sync. The comparison screens label the last
 * two with `CATALOG_COMPARE_REASON_KEYS` and `CATALOG_EVIDENCE_KEYS` below.
 *
 * The facts some refusals carry (the HTTP status of a failed fetch, the line
 * of an overlong entry) travel only with a refusal raised while the request
 * is answered; a sync reads the list after it answers, so a failed snapshot
 * keeps the code alone and these translations never need the facts.
 */
export const CATALOG_SOURCE_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  CATALOG_SOURCE_FILE_AUTHENTICATION_REQUIRED: "error.authenticationRequired",
  CATALOG_SOURCE_FILE_NO_MOVIES_OR_SERIES:
    "catalogSources.refusal.fileNoMoviesOrSeries",
  CATALOG_SOURCE_FILE_UPLOAD_INTERRUPTED:
    "catalogSources.refusal.fileUploadInterrupted",
  CATALOG_SOURCE_FILE_NOT_CONVERTIBLE:
    "catalogSources.refusal.fileNotConvertible",
  CATALOG_SOURCE_FILE_ANALYSIS_INVALID:
    "catalogSources.refusal.fileAnalysisInvalid",
  CATALOG_SOURCE_FILE_ANALYSIS_BUSY: "catalogSources.refusal.fileAnalysisBusy",
  CATALOG_SOURCE_FILE_STORAGE_FAILED: "catalogSources.uploadError",
  CATALOG_SOURCE_FILE_UPLOAD_REQUIRED:
    "catalogSources.refusal.fileUploadRequired",
  CATALOG_SOURCE_FILE_PENDING_LIMIT: "catalogSources.refusal.filePendingLimit",
  CATALOG_SOURCE_FILE_SPACE_LOW: "catalogSources.refusal.fileSpaceLow",
  CATALOG_SOURCE_FILE_UNKNOWN: "catalogSources.refusal.fileUnknown",
  CATALOG_SOURCE_FILE_DISCARD_FAILED:
    "catalogSources.refusal.fileDiscardFailed",
  CATALOG_SOURCE_FILE_INVALID: "catalogSources.refusal.fileInvalid",
  CATALOG_SOURCE_FILE_TOO_LARGE: "catalogSources.refusal.fileTooLarge",
  CATALOG_SOURCE_ACCOUNT_CHECK_UNSUPPORTED:
    "catalogSources.refusal.accountCheckUnsupported",
  CATALOG_SOURCE_ACCOUNT_RESPONSE_INVALID:
    "catalogSources.refusal.accountResponseInvalid",
  CATALOG_SOURCE_ACCOUNT_CONNECTIONS_INVALID:
    "catalogSources.refusal.accountConnectionsInvalid",
  CATALOG_SOURCE_ACCOUNT_INPUT_INVALID:
    "catalogSources.refusal.accountInputInvalid",
  CATALOG_SOURCE_ACCOUNT_LIMIT_REACHED:
    "catalogSources.refusal.accountLimitReached",
  CATALOG_SOURCE_ACCOUNT_NOT_FOUND: "catalogSources.refusal.accountNotFound",
  CATALOG_SOURCE_ACCOUNT_ORDER_INVALID:
    "catalogSources.refusal.accountOrderInvalid",
  CATALOG_SOURCE_NAME_REQUIRED: "catalogSources.refusal.nameRequired",
  CATALOG_SOURCE_NAME_INVALID: "catalogSources.refusal.nameInvalid",
  CATALOG_SOURCE_NAME_TAKEN: "catalogSources.refusal.nameTaken",
  CATALOG_SOURCE_NAME_CONTAINS_SECRET:
    "catalogSources.refusal.nameContainsSecret",
  CATALOG_SOURCE_LIMIT_REACHED: "catalogSources.refusal.limitReached",
  CATALOG_SOURCE_URL_REQUIRED: "catalogSources.refusal.urlRequired",
  CATALOG_SOURCE_URL_INVALID: "catalogSources.refusal.urlInvalid",
  CATALOG_SOURCE_URL_SCHEME_UNSUPPORTED:
    "catalogSources.refusal.urlSchemeUnsupported",
  CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS:
    "catalogSources.refusal.urlEmbeddedCredentials",
  CATALOG_SOURCE_INTERVAL_INVALID: "catalogSources.refusal.intervalInvalid",
  CATALOG_SOURCE_ARCHIVED: "catalogSources.refusal.archived",
  CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE:
    "catalogSources.refusal.encryptionKeyUnavailable",
  CATALOG_SOURCE_URL_UNREADABLE: "catalogSources.refusal.urlUnreadable",
  CATALOG_SOURCE_EDIT_CONFLICT: "catalogSources.refusal.editConflict",
  CATALOG_SOURCE_DESTINATION_PRIVATE:
    "catalogSources.refusal.destinationPrivate",
  CATALOG_SOURCE_DESTINATION_BLOCKED:
    "catalogSources.refusal.destinationBlocked",
  CATALOG_SOURCE_DESTINATION_UNRESOLVED:
    "catalogSources.refusal.destinationUnresolved",
  CATALOG_SOURCE_REDIRECT_INVALID: "catalogSources.refusal.redirectInvalid",
  CATALOG_SOURCE_REDIRECT_LIMIT_EXCEEDED:
    "catalogSources.refusal.redirectLimitExceeded",
  CATALOG_SOURCE_FETCH_FAILED: "catalogSources.refusal.fetchFailed",
  CATALOG_SOURCE_FETCH_TIMEOUT: "catalogSources.refusal.fetchTimeout",
  CATALOG_SOURCE_BODY_TOO_LARGE: "catalogSources.refusal.bodyTooLarge",
  CATALOG_SOURCE_NOT_M3U: "catalogSources.refusal.notM3u",
  CATALOG_SOURCE_HLS_MANIFEST: "catalogSources.refusal.hlsManifest",
  CATALOG_SOURCE_ACQUISITION_WITHDRAWN:
    "catalogSources.refusal.acquisitionWithdrawn",
  CATALOG_SOURCE_ACQUISITION_TARGET_DIVERGENT:
    "catalogSources.refusal.acquisitionTargetDivergent",
  CATALOG_SOURCE_ACQUISITION_TARGET_REQUIRED:
    "catalogSources.refusal.acquisitionTargetRequired",
  CATALOG_SOURCE_ACQUISITION_TARGET_INVALID:
    "catalogSources.refusal.acquisitionTargetInvalid",
  CATALOG_SOURCE_ACQUISITION_KIND_UNSUPPORTED:
    "catalogSources.refusal.acquisitionKindUnsupported",
  CATALOG_SOURCE_ACQUISITION_TARGET_BUSY:
    "catalogSources.refusal.acquisitionTargetBusy",
  CATALOG_SOURCE_ACQUISITION_DISABLED:
    "catalogSources.refusal.acquisitionDisabled",
  CATALOG_SOURCE_ACQUISITION_OFFER_LIMIT:
    "catalogSources.refusal.acquisitionOfferLimit",
  CATALOG_SOURCE_ACQUISITION_EPISODE_LIMIT:
    "catalogSources.refusal.acquisitionEpisodeLimit",
  CATALOG_SOURCE_OFFER_URL_MISSING: "catalogSources.refusal.offerUrlMissing",
  CATALOG_SOURCE_OFFER_URL_AMBIGUOUS:
    "catalogSources.refusal.offerUrlAmbiguous",
  CATALOG_SOURCE_OFFER_FILENAME_INVALID:
    "catalogSources.refusal.offerFilenameInvalid",
  CATALOG_SOURCE_ACQUISITION_CONNECTIONS_INVALID:
    "catalogSources.refusal.acquisitionConnectionsInvalid",
  CATALOG_SOURCE_ACQUISITION_UPLOAD_UNAVAILABLE:
    "catalogSources.refusal.acquisitionUploadUnavailable",
  CATALOG_SOURCE_LINE_TOO_LONG: "catalogSources.refusal.lineTooLong",
  CATALOG_SOURCE_TOO_MANY_ENTRIES: "catalogSources.refusal.tooManyEntries",
  CATALOG_SOURCE_TOO_MANY_CREDENTIALS:
    "catalogSources.refusal.tooManyCredentials",
  CATALOG_SOURCE_TRUNCATED: "catalogSources.refusal.truncated",
  CATALOG_SOURCE_EMPTY: "catalogSources.refusal.empty",
  CATALOG_SOURCE_MASS_WITHDRAWAL: "catalogSources.refusal.massWithdrawal",
  CATALOG_SOURCE_RECOVERY_PENDING: "catalogSources.refusal.recoveryPending",
  CATALOG_SOURCE_SYNC_IN_PROGRESS: "catalogSources.refusal.syncInProgress",
  CATALOG_SOURCE_SYNC_SUPERSEDED: "catalogSources.refusal.syncSuperseded",
  CATALOG_SOURCE_SYNC_INTERRUPTED: "catalogSources.refusal.syncInterrupted",
  CATALOG_SOURCE_SYNC_ABORTED: "catalogSources.refusal.syncAborted",
  CATALOG_SOURCE_ACCOUNT_AUTH_REFUSED:
    "catalogSources.refusal.accountAuthRefused",
  CATALOG_SOURCE_ACCOUNT_PROVIDER_LIMIT:
    "catalogSources.refusal.accountProviderLimit",
  CATALOG_SOURCE_ACCOUNT_EXPIRED: "catalogSources.refusal.accountExpired",
  CATALOG_SOURCE_NO_ELIGIBLE_ACCOUNT:
    "catalogSources.refusal.noEligibleAccount",
  CATALOG_SOURCE_NOT_FOUND: "catalogSources.refusal.notFound",
  CATALOG_SOURCE_UPLOAD_HAS_NO_URL: "catalogSources.refusal.uploadHasNoUrl",
  CATALOG_SOURCE_UPLOAD_INVALID: "catalogSources.refusal.uploadInvalid",
  CATALOG_SOURCE_UPLOAD_ORIGIN_URL: "catalogSources.refusal.uploadOriginUrl",
  // Both mean the page the client holds can no longer be continued.
  CATALOG_SOURCE_PAGE_CURSOR_INVALID: "catalogSources.refusal.pageCursorStale",
  CATALOG_SOURCE_PAGE_CURSOR_STALE: "catalogSources.refusal.pageCursorStale",
  CATALOG_COMPARISON_CURSOR_STALE: "catalogSources.refusal.pageCursorStale",
  CATALOG_SOURCE_PAGE_LIMIT_INVALID: "catalogSources.refusal.pageLimitInvalid",
  CATALOG_SOURCE_ID_INVALID: "catalogSources.refusal.idInvalid",
  CATALOG_SOURCE_OFFER_KEY_INVALID: "catalogSources.refusal.offerKeyInvalid",
  CATALOG_SOURCE_DECISION_TARGET_INVALID:
    "catalogSources.refusal.decisionTargetInvalid",
  CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE:
    "catalogSources.refusal.decisionOfferNotActive",
  CATALOG_COMPARISON_LOCAL_READ_FAILED:
    "catalogSources.refusal.comparisonLocalReadFailed",
  CATALOG_COMPARISON_LOCAL_FACTS_INCONSISTENT:
    "catalogSources.refusal.comparisonLocalFactsInconsistent",
  CATALOG_COMPARISON_BATCH_TOO_LARGE:
    "catalogSources.refusal.comparisonBatchTooLarge",
  CATALOG_COMPARISON_DECISION_INVALID:
    "catalogSources.refusal.comparisonDecisionInvalid",
  CATALOG_COMPARISON_ROW_INVALID: "catalogSources.refusal.comparisonRowInvalid",
};

/** The translation key for a stored or refused catalog source code, if known. */
export function catalogSourceReasonKey(
  code: string | null | undefined,
): string | null {
  if (typeof code !== "string") return null;
  return Object.hasOwn(CATALOG_SOURCE_REFUSAL_KEYS, code)
    ? CATALOG_SOURCE_REFUSAL_KEYS[code]
    : null;
}

/**
 * What to show for a stored code, such as the reason of a failed sync: its
 * translation when this client knows it, otherwise the code itself, which is
 * stable and names the condition.
 */
export function catalogSourceReasonText(code: string, t: Translate): string {
  const key = catalogSourceReasonKey(code);
  return key ? t(key) : code;
}

/** The error code a catalog reason travels under when it is not a validation. */
export const CATALOG_SOURCE_REASON_ERROR_CODES: Readonly<
  Record<string, string>
> = {
  CATALOG_SOURCE_NOT_FOUND: "NOT_FOUND",
};

const VALIDATION_ERROR = "VALIDATION_ERROR";

/** The error code `reason` travels under. */
function errorCodeOfReason(reason: string): string {
  return Object.hasOwn(CATALOG_SOURCE_REASON_ERROR_CODES, reason)
    ? CATALOG_SOURCE_REASON_ERROR_CODES[reason]
    : VALIDATION_ERROR;
}

const REFUSAL_ERROR_CODES = [
  VALIDATION_ERROR,
  ...new Set(Object.values(CATALOG_SOURCE_REASON_ERROR_CODES)),
];

/**
 * The translation key for the reason a catalog sources request was refused,
 * read by the pair of error code and reason the server sends together.
 */
export function catalogSourceRefusalKey(error: unknown): string | null {
  for (const errorCode of REFUSAL_ERROR_CODES) {
    const reason = graphQlErrorExtension(error, errorCode, "reason");
    if (reason !== null && errorCodeOfReason(reason) === errorCode) {
      const key = catalogSourceReasonKey(reason);
      if (key) return key;
    }
  }
  return null;
}

/**
 * What to show for a failed catalog sources request: the translated reason
 * when the server named one this client knows, otherwise the server's own
 * sentence, and `fallback` when the failure carries no usable sentence.
 */
export function catalogSourceErrorMessage(
  error: unknown,
  t: Translate,
  fallback: string,
): string {
  const key = catalogSourceRefusalKey(error);
  return key ? t(key) : userFacingGraphQlErrorMessage(error, fallback, t);
}

const PAGE_CURSOR_REASONS = new Set([
  "CATALOG_SOURCE_PAGE_CURSOR_INVALID",
  "CATALOG_SOURCE_PAGE_CURSOR_STALE",
]);

/**
 * Whether the server refused the page cursor, so that page cannot be read
 * again and the list starts over from its first page.
 */
export function catalogSourcePageCursorRefused(error: unknown): boolean {
  const reason = graphQlErrorExtension(error, VALIDATION_ERROR, "reason");
  return reason !== null && PAGE_CURSOR_REASONS.has(reason);
}

const COMPARISON_CURSOR_REASONS = new Set([
  ...PAGE_CURSOR_REASONS,
  "CATALOG_COMPARISON_CURSOR_STALE",
]);

/**
 * Whether the server refused the cursor of a comparison page, as it does
 * once a later round or a new list replaced the one the cursor walked, so
 * the view starts over from its first page.
 */
export function catalogComparisonCursorRefused(error: unknown): boolean {
  const reason = graphQlErrorExtension(error, VALIDATION_ERROR, "reason");
  return reason !== null && COMPARISON_CURSOR_REASONS.has(reason);
}

/**
 * Why the comparison left an offer uncertain (a row's `reasonCode`), said in
 * the viewer's language.
 */
export const CATALOG_COMPARE_REASON_KEYS: Readonly<Record<string, string>> = {
  CATALOG_SOURCE_COMPARE_AMBIGUOUS: "catalogComparison.reason.ambiguous",
  CATALOG_SOURCE_COMPARE_LOW_CONFIDENCE:
    "catalogComparison.reason.lowConfidence",
  CATALOG_SOURCE_COMPARE_TOO_MANY_CANDIDATES:
    "catalogComparison.reason.tooManyCandidates",
  CATALOG_SOURCE_COMPARE_EPISODE_UNKNOWN:
    "catalogComparison.reason.episodeUnknown",
  CATALOG_SOURCE_COMPARE_KIND_UNKNOWN: "catalogComparison.reason.kindUnknown",
  CATALOG_SOURCE_COMPARE_TARGET_REMOVED:
    "catalogComparison.reason.targetRemoved",
  CATALOG_SOURCE_COMPARE_POSSESSION_UNKNOWN:
    "catalogComparison.reason.possessionUnknown",
};

/** What made a local title a candidate for an offer (a candidate's `reason`). */
export const CATALOG_EVIDENCE_KEYS: Readonly<Record<string, string>> = {
  CATALOG_SOURCE_EVIDENCE_IMDB: "catalogComparison.evidence.imdb",
  CATALOG_SOURCE_EVIDENCE_TITLE_YEAR: "catalogComparison.evidence.titleYear",
  CATALOG_SOURCE_EVIDENCE_TITLE_YEAR_MISSING:
    "catalogComparison.evidence.titleYearMissing",
  CATALOG_SOURCE_EVIDENCE_TITLE_YEAR_ADJACENT:
    "catalogComparison.evidence.titleYearAdjacent",
  CATALOG_SOURCE_EVIDENCE_SERIES_EPISODE:
    "catalogComparison.evidence.seriesEpisode",
  CATALOG_SOURCE_EVIDENCE_SERIES_WITHOUT_EPISODE:
    "catalogComparison.evidence.seriesWithoutEpisode",
};

function labelOf(
  keys: Readonly<Record<string, string>>,
  code: string,
  t: Translate,
): string {
  return Object.hasOwn(keys, code) ? t(keys[code]) : code;
}

/**
 * A row's reason code in translation; a code this client does not know is
 * shown as itself, which is stable and names the condition.
 */
export function catalogCompareReasonText(code: string, t: Translate): string {
  return labelOf(CATALOG_COMPARE_REASON_KEYS, code, t);
}

/** A candidate's evidence code in translation, or the code itself. */
export function catalogEvidenceText(code: string, t: Translate): string {
  return labelOf(CATALOG_EVIDENCE_KEYS, code, t);
}
