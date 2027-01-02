import {
  graphQlErrorExtension,
  hasGraphQlErrorReason,
  userFacingGraphQlErrorMessage,
  type ErrorTranslate,
} from "../graphql/error-message.ts";
import type {
  ListedSource,
  ListedSourceKind,
  SourceProgramInput,
} from "../graphql/source-list.ts";
import {
  localExpirationToUtc,
  utcToLocalExpiration,
} from "./catalog-source-accounts.ts";
import type { DecisionTagSymbol, DecisionTagTone } from "./decision-tags.ts";

/**
 * The name of each kind and the settings page that registers it. An external
 * program has no page: it is edited on the list itself.
 */
export const LISTED_SOURCE_KINDS = {
  DRIVE: { key: "settings.googleDrive", section: "googleDrive" },
  DOWNLOAD_SERVICE: {
    key: "downloadService.title",
    section: "downloadService",
  },
  PLAYLIST: { key: "sourceList.playlist", section: "catalogSources" },
  TELEGRAM: { key: "settings.telegram", section: "telegram" },
  PROGRAM: { key: "sourceList.program", section: null },
  INDEXER: { key: "settings.pluginCategoryIndexer", section: "indexers" },
  DOWNLOAD_CLIENT: {
    key: "settings.indexerDownloadClient",
    section: "downloadClients",
  },
} as const satisfies Record<
  ListedSourceKind,
  { key: string; section: string | null }
>;

/** A kind without a name of its own goes by the name of the kind. */
export function listedSourceName(
  source: ListedSource,
  t: ErrorTranslate,
): string {
  const name = source.name ?? t(LISTED_SOURCE_KINDS[source.kind].key);
  return source.account ? `${name} · ${source.account}` : name;
}

type StateTag = {
  key: string;
  tone: DecisionTagTone;
  symbol: DecisionTagSymbol;
  count?: number;
};

/** The tag of a source, or null when it is off and has nothing else to say. */
export function listedSourceTag(source: ListedSource): StateTag | null {
  switch (source.state) {
    case "READY":
      return source.enabled
        ? { key: "sourceList.ready", tone: "positive", symbol: "link" }
        : null;
    case "EXPIRING":
      return {
        key: "catalogSources.accounts.expiring",
        tone: "warning",
        symbol: "alert",
        count: source.daysLeft ?? 0,
      };
    case "EXPIRED":
      return {
        key: "catalogSources.accounts.expired",
        tone: "negative",
        symbol: "block",
      };
    case "NO_PROGRAM":
      return {
        key: "sourceList.noProgram",
        tone: "info",
        symbol: "question",
      };
    case "ERROR":
      return { key: "sourceList.error", tone: "negative", symbol: "alert" };
  }
}

/** Why nothing fetches from the source yet, in one short sentence. */
export function listedSourceHintKey(source: ListedSource): string | null {
  if (source.state !== "NO_PROGRAM") return null;
  if (source.kind !== "PROGRAM") return "sourceList.hint.unused";
  return source.serverId
    ? "sourceList.hint.silent"
    : "sourceList.hint.noServer";
}

export type SourceProgramDraft = {
  name: string;
  enabled: boolean;
  /** Local date. The program is good until the end of that day. */
  validDate: string;
  serverId: string;
};

const savedDate = (source: ListedSource | null) =>
  utcToLocalExpiration(source?.validUntil ?? null).split("T")[0];

export function sourceProgramDraft(
  source: ListedSource | null,
): SourceProgramDraft {
  return {
    name: source?.name ?? "",
    enabled: source?.enabled ?? true,
    validDate: savedDate(source),
    serverId: source?.serverId ?? "",
  };
}

/** Null when the date cannot be read. An untouched date keeps its saved time. */
export function sourceProgramInput(
  draft: SourceProgramDraft,
  source: ListedSource | null,
): SourceProgramInput | null {
  const validUntil =
    draft.validDate === savedDate(source)
      ? (source?.validUntil ?? null)
      : localExpirationToUtc(draft.validDate && `${draft.validDate}T23:59`);
  if (validUntil === undefined) return null;
  return {
    name: draft.name.trim(),
    enabled: draft.enabled,
    validUntil,
    serverId: draft.serverId || null,
  };
}

export const SOURCE_LIST_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  SOURCE_LIST_NOT_FOUND: "error.reason.SOURCE_LIST_NOT_FOUND",
  SOURCE_LIST_PROGRAM_INVALID: "error.reason.SOURCE_LIST_PROGRAM_INVALID",
  SOURCE_LIST_PROGRAM_LIMIT: "error.reason.SOURCE_LIST_PROGRAM_LIMIT",
};

/** The source, or the one whose place it was to take, is no longer registered. */
export function isListedSourceGone(error: unknown): boolean {
  return hasGraphQlErrorReason(error, "SOURCE_LIST_NOT_FOUND", "NOT_FOUND");
}

export function sourceListErrorMessage(
  error: unknown,
  fallback: string,
  t: ErrorTranslate,
): string {
  const reason = isListedSourceGone(error)
    ? "SOURCE_LIST_NOT_FOUND"
    : graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  return reason && Object.hasOwn(SOURCE_LIST_REFUSAL_KEYS, reason)
    ? t(SOURCE_LIST_REFUSAL_KEYS[reason])
    : userFacingGraphQlErrorMessage(error, fallback, t);
}
