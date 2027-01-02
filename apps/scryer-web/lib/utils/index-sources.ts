import {
  graphQlErrorExtension,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";
import type {
  IndexSource,
  IndexSourceInput,
} from "../graphql/index-sources.ts";
import type { DecisionTagSymbol, DecisionTagTone } from "./decision-tags.ts";

type ResultTag = {
  key: string;
  tone: DecisionTagTone;
  symbol: DecisionTagSymbol;
};

const refused = (key: string): ResultTag => ({
  key,
  tone: "negative",
  symbol: "block",
});
const failed = (key: string): ResultTag => ({
  key,
  tone: "warning",
  symbol: "alert",
});

/** What the last read of a site found, by the code the server stores. */
export const INDEX_SOURCE_RESULT_TAGS: Readonly<Record<string, ResultTag>> = {
  INDEX_SOURCE_READ: {
    key: "indexSources.result.read",
    tone: "positive",
    symbol: "link",
  },
  INDEX_SOURCE_PRIVATE_ADDRESS: refused("indexSources.result.privateAddress"),
  INDEX_SOURCE_ROBOTS: refused("indexSources.result.robots"),
  INDEX_SOURCE_CHALLENGE: refused("indexSources.result.challenge"),
  INDEX_SOURCE_LOGIN: refused("indexSources.result.login"),
  INDEX_SOURCE_PASSWORD: refused("indexSources.result.password"),
  INDEX_SOURCE_NOT_FOUND: failed("indexSources.result.notFound"),
  INDEX_SOURCE_UNREACHABLE: failed("error.fallback.connectionFailed"),
  INDEX_SOURCE_TIMEOUT: failed("settings.proxyTimeout"),
  INDEX_SOURCE_REDIRECT: failed("downloadService.redirect"),
  INDEX_SOURCE_RATE_LIMITED: failed("downloadService.limited"),
  INDEX_SOURCE_SITE_ERROR: failed("indexSources.result.siteError"),
  INDEX_SOURCE_TOO_LARGE: failed("downloadService.large"),
  INDEX_SOURCE_FORMAT: {
    key: "indexSources.result.format",
    tone: "warning",
    symbol: "question",
  },
};

export const INDEX_SOURCE_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  INDEX_SOURCE_NAME: "indexSources.refusal.name",
  INDEX_SOURCE_ADDRESS: "indexSources.refusal.address",
  INDEX_SOURCE_PASSWORD_INVALID: "indexSources.refusal.passwordInvalid",
  INDEX_SOURCE_PASSWORD_REENTER: "indexSources.refusal.passwordReenter",
  INDEX_SOURCE_VAULT: "error.reason.SECURITY_CREDENTIALS_UNAVAILABLE",
  INDEX_SOURCE_DUPLICATE: "indexSources.refusal.duplicate",
  INDEX_SOURCE_LIMIT: "indexSources.refusal.limit",
  INDEX_SOURCE_MISSING: "indexSources.refusal.missing",
  INDEX_SOURCE_CONFLICT: "indexSources.refusal.conflict",
  INDEX_SOURCE_BUSY: "indexSources.refusal.busy",
};

export function indexSourceResultTag(code: string): ResultTag | null {
  return Object.hasOwn(INDEX_SOURCE_RESULT_TAGS, code)
    ? INDEX_SOURCE_RESULT_TAGS[code]
    : null;
}

export function indexSourceErrorMessage(
  error: unknown,
  t: ErrorTranslate,
): string {
  const reason = graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  return reason !== null && Object.hasOwn(INDEX_SOURCE_REFUSAL_KEYS, reason)
    ? t(INDEX_SOURCE_REFUSAL_KEYS[reason])
    : userFacingGraphQlErrorMessage(
        error,
        t("error.fallback.connectionFailed"),
        t,
      );
}

export type IndexSourceDraft = {
  name: string;
  baseUrl: string;
  password: string;
  removePassword: boolean;
};

/** An empty password keeps the saved one, unless its removal was asked for. */
export function indexSourceInput(draft: IndexSourceDraft): IndexSourceInput {
  const input: IndexSourceInput = {
    name: draft.name.trim(),
    baseUrl: draft.baseUrl.trim(),
  };
  if (draft.removePassword) input.removePassword = true;
  else if (draft.password) input.password = draft.password;
  return input;
}

/** The list with one site replaced where it stands, or added at the end. */
export function withIndexSource(
  sources: readonly IndexSource[],
  saved: IndexSource,
): IndexSource[] {
  const position = sources.findIndex(({ id }) => id === saved.id);
  return position < 0
    ? [...sources, saved]
    : sources.map((source, index) => (index === position ? saved : source));
}
