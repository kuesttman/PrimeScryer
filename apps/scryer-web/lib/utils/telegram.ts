import qrcode from "qrcode-generator";
import {
  graphQlErrorExtension,
  hasGraphQlErrorCode,
} from "../graphql/error-message.ts";

export const TELEGRAM_REFUSAL_KEYS: Readonly<Record<string, string>> = {
  TELEGRAM_INVALID_CREDENTIALS: "telegram.refusal.invalidCredentials",
  TELEGRAM_INVALID_SESSION: "telegram.refusal.invalidSession",
  TELEGRAM_INVALID_STATE: "telegram.refusal.invalidState",
  TELEGRAM_INVALID_PHONE: "telegram.refusal.invalidPhone",
  TELEGRAM_INVALID_CODE: "telegram.refusal.invalidCode",
  TELEGRAM_CODE_EXPIRED: "telegram.refusal.codeExpired",
  TELEGRAM_QR_EXPIRED: "telegram.refusal.qrExpired",
  TELEGRAM_PASSWORD_REQUIRED: "telegram.refusal.passwordRequired",
  TELEGRAM_INVALID_PASSWORD: "telegram.refusal.invalidPassword",
  TELEGRAM_UNSUPPORTED_LOGIN: "telegram.refusal.unsupportedLogin",
  TELEGRAM_MIGRATE: "telegram.refusal.migrate",
  TELEGRAM_FLOOD_WAIT: "telegram.refusal.floodWait",
  TELEGRAM_CONNECTION_LIMIT: "telegram.refusal.connectionLimit",
  TELEGRAM_LOGOUT_UNCONFIRMED: "telegram.refusal.logoutUnconfirmed",
  TELEGRAM_CANCELLED: "telegram.refusal.cancelled",
  TELEGRAM_TIMEOUT: "telegram.refusal.timeout",
  TELEGRAM_UNAVAILABLE: "telegram.refusal.unavailable",
  TELEGRAM_INVALID_RESPONSE: "telegram.refusal.invalidResponse",
  TELEGRAM_REJECTED: "telegram.refusal.rejected",
  TELEGRAM_TRUNCATED: "telegram.refusal.truncated",
  TELEGRAM_BUSY: "telegram.refusal.busy",
  TELEGRAM_LOGIN_EXPIRED: "telegram.refusal.loginExpired",
  TELEGRAM_KEY_UNAVAILABLE: "telegram.refusal.keyUnavailable",
  TELEGRAM_SECRET_UNREADABLE: "telegram.refusal.secretUnreadable",
  TELEGRAM_CHANNEL_ABSENT: "telegram.refusal.channelAbsent",
  TELEGRAM_CHANNEL_DISABLED: "telegram.refusal.channelDisabled",
  TELEGRAM_CHANNEL_INACCESSIBLE: "telegram.refusal.channelInaccessible",
  TELEGRAM_HISTORY_WITHHELD: "telegram.refusal.historyWithheld",
  TELEGRAM_HISTORY_IN_PROGRESS: "telegram.refusal.historyInProgress",
  TELEGRAM_CHANNEL_LIMIT: "telegram.refusal.channelLimit",
  TELEGRAM_INVALID_REQUEST: "telegram.refusal.invalidRequest",
  TELEGRAM_NOT_CONFIGURED: "telegram.refusal.notConfigured",
  TELEGRAM_STORE: "telegram.refusal.store",
  TELEGRAM_LEAVE_UNCONFIRMED: "telegram.refusal.leaveUnconfirmed",
  TELEGRAM_LEAVE_SOURCE_UNCONFIRMED: "telegram.refusal.leaveSourceUnconfirmed",
  TELEGRAM_CHANNEL_OWNED: "telegram.refusal.channelOwned",
  TELEGRAM_CHANNEL_CHANGED: "telegram.refusal.channelChanged",
  TELEGRAM_CHANNEL_UNKNOWN: "telegram.refusal.channelUnknown",
};
export const TELEGRAM_REASON_KEYS: Readonly<Record<string, string>> = {
  TELEGRAM_CONTENT: "telegram.reason.content",
  TELEGRAM_FORMAT: "telegram.reason.format",
  TELEGRAM_LANGUAGE: "telegram.reason.language",
  TELEGRAM_CONTRARY: "telegram.reason.contrary",
  TELEGRAM_GROUP: "telegram.reason.group",
  TELEGRAM_VIDEOS: "telegram.reason.videos",
  TELEGRAM_DOCUMENTS: "telegram.reason.documents",
  TELEGRAM_EMPTY: "telegram.reason.empty",
  TELEGRAM_NO_EVIDENCE: "telegram.reason.noEvidence",
  TELEGRAM_NO_MATCHES: "telegram.reason.noMatches",
  TELEGRAM_EPISODES: "telegram.reason.episodes",
  TELEGRAM_MOVIES: "telegram.reason.movies",
  TELEGRAM_MIXED_SAMPLE: "telegram.reason.mixedSample",
};

export function errorKey(error: unknown): string {
  if (
    hasGraphQlErrorCode(error, "FORBIDDEN") ||
    hasGraphQlErrorCode(error, "UNAUTHORIZED")
  )
    return "status.permissionDenied";
  const reason =
    typeof error === "string"
      ? error
      : graphQlErrorExtension(error, "VALIDATION_ERROR", "reason");
  return reason && Object.hasOwn(TELEGRAM_REFUSAL_KEYS, reason)
    ? TELEGRAM_REFUSAL_KEYS[reason]
    : "telegram.refusal.unavailable";
}

export type Login = {
  phase: "QR" | "CODE" | "PASSWORD" | "IDLE";
  qrUrl: string | null;
  qrExpiresAt: string | null;
  expiresAt: string | null;
};
export type TelegramStatus = {
  telegramConnection: {
    configured?: boolean;
    connected: boolean;
    revocationPending: boolean;
    publicName?: string | null;
    lastError: string | null;
  };
  telegramLogin?: Login;
  telegramDiscovery: {
    running: boolean;
    processed: number;
    waitUntil: string | null;
    error: string | null;
  };
  telegramDepartures?: Departures;
};
export type Departure = {
  id: string;
  name: string;
  status:
    | "PENDING"
    | "LEFT"
    | "LEFT_UNSAVED"
    | "ALREADY_ABSENT"
    | "REFUSED"
    | "UNKNOWN"
    | "POSTPONED";
  code: string | null;
  waitSeconds: number | null;
};
export type Departures = {
  running: boolean;
  startedAt: string | null;
  channels: Departure[];
};

// A short batch can start and end between two reads of the status.
export function departuresEnded(previous?: Departures, next?: Departures) {
  return (
    !!previous &&
    !!next &&
    !next.running &&
    (previous.running || previous.startedAt !== next.startedAt)
  );
}

// Monitored dialogs take part only when the operator included them.
export function leaveRequest(channels: Channel[], includeSources: boolean) {
  return channels
    .filter((channel) => includeSources || !channel.enabled)
    .map(({ id, name, enabled }) => ({ id, name, sourceConfirmed: enabled }));
}
export function remaining(deadline: string | null, now: number) {
  return deadline
    ? Math.max(0, Math.ceil((Date.parse(deadline) - now) / 1000)) || 0
    : 0;
}
export function loginStep(login: Login, now: number) {
  if (login.phase === "IDLE") return "IDLE";
  if (!remaining(login.expiresAt, now)) return "EXPIRED";
  if (login.phase === "QR" && !remaining(login.qrExpiresAt, now))
    return "QR_EXPIRED";
  return login.phase;
}
export function shouldPoll(
  phase: Login["phase"],
  running: boolean,
  visible: boolean,
) {
  return visible && (phase !== "IDLE" || running);
}

// Draw modules directly. The login URI must never become an image src or link.
export function qrPath(uri: string | null) {
  if (!uri || !/^tg:\/\/login\?token=[\w-]{1,512}$/.test(uri)) return null;
  const code = qrcode(0, "M");
  code.addData(uri);
  code.make();
  const width = code.getModuleCount();
  const margin = 4;
  let path = "";
  for (let y = 0; y < width; y++) {
    for (let x = 0; x < width; x++) {
      if (code.isDark(y, x))
        path += "M" + (x + margin) + " " + (y + margin) + "h1v1h-1z";
    }
  }
  return { path, size: width + 2 * margin };
}

export type Counts = {
  total: number;
  suggested: number;
  maybe: number;
  none: number;
  enabled: number;
  absent: number;
  archived: number;
};
export type Library = { id: string; name: string; facet: string };
export const levels = ["SUGGESTED", "MAYBE", "NONE"] as const;
type Level = (typeof levels)[number];
type Kind = "CHANNEL" | "GROUP";
export type Channel = {
  id: string;
  name: string;
  username: string | null;
  kind: Kind;
  archived: boolean;
  restricted: boolean;
  inexact: boolean;
  level: Level;
  present: boolean;
  enabled: boolean;
  libraryId: string | null;
  missing: number;
  history: {
    reading: boolean;
    filesRead: number;
    exhausted: boolean;
    pendingHigh: number;
    stopReason: string | null;
    lastReadAt: string | null;
  };
  reasons: { code: string; count: number; total: number | null }[];
};

export function discoveryProgress(
  processed: number,
  format: (value: number) => string,
) {
  // Use the base plural at zero (pt-BR groups 0 with 1 in Intl.PluralRules).
  return { count: processed || undefined, amount: format(processed) };
}

export function focusTarget<T>(
  ownsFocus: boolean,
  fallback: T | null,
  next?: T | null,
  previous?: T | null,
) {
  return ownsFocus ? (next ?? previous ?? fallback) : null;
}

// Attach this ref only while a control is enabled. React detaches it
// before removing the node or applying disabled, while focus is observable.
export function restoreTelegramFocus(
  node: HTMLElement | null,
  fallback?: { current: HTMLElement | null },
) {
  if (!node) return;
  return () => {
    const row = node.tagName === "LI";
    focusTarget(
      node.contains(node.ownerDocument.activeElement),
      fallback?.current ??
        node.parentElement?.closest<HTMLElement>("[data-telegram-focus]") ??
        null,
      row ? (node.nextElementSibling as HTMLElement | null) : null,
      row ? (node.previousElementSibling as HTMLElement | null) : null,
    )?.focus({ preventScroll: true });
  };
}

export function canSuggest(channel: Channel) {
  return channel.level === "SUGGESTED" && channel.present && !channel.enabled;
}

export function selectedSuggestions(
  rows: Channel[],
  excluded: ReadonlySet<string>,
) {
  return rows
    .filter((r) => canSuggest(r) && !excluded.has(r.id))
    .map((r) => r.id);
}

export type Filters = {
  level?: Level;
  kind?: Kind;
  enabled?: boolean;
  archived?: boolean;
  search?: string;
};
export type Cursor = { level: Level; offset: number };
export type ChannelRequest = Filters & Cursor & { limit: number };
export type Page = { rows: Channel[]; next: Cursor | null };
const PAGE_SIZE = 50;

// The API sorts by name within each level. A cursor can cross two level
// boundaries, but never needs to read the pages before it. Counts do not
// intersect level with activation or archive status. Look ahead for those filters.
export async function channelPage(
  filters: Filters,
  cursor: Cursor | null,
  read: (request: ChannelRequest) => Promise<Channel[]>,
  counts: Counts,
): Promise<Page> {
  const rows: Channel[] = [];
  const sizes = {
    SUGGESTED: counts.suggested,
    MAYBE: counts.maybe,
    NONE: counts.none,
  };
  const ordered = filters.level ? [filters.level] : levels;
  for (const level of ordered.slice(
    cursor ? ordered.indexOf(cursor.level) : 0,
  )) {
    const offset = cursor?.level === level ? cursor.offset : 0;
    const left = sizes[level] - offset;
    if (left <= 0) continue;
    const space = PAGE_SIZE - rows.length;
    const exact =
      filters.enabled === undefined && filters.archived === undefined;
    if (exact && !space) return { rows, next: { level, offset } };
    const limit = Math.min(left, space + (exact ? 0 : 1));
    const batch = await read({ ...filters, level, offset, limit });
    rows.push(...batch.slice(0, space));
    if (
      batch.length > space ||
      (exact && left > space && batch.length === space)
    )
      return { rows, next: { level, offset: offset + space } };
  }
  return { rows, next: null };
}
export function clock(seconds: number) {
  return Math.floor(seconds / 60) + ":" + String(seconds % 60).padStart(2, "0");
}

export function destinationChoices(
  libraries: Iterable<Library>,
  saved: string | null,
  isVisible: (facet: string) => boolean,
) {
  return Array.from(libraries).filter(
    (lib) => lib.id === saved || isVisible(lib.facet),
  );
}

export function historyState(
  { history, enabled, present }: Channel,
  connected: boolean,
): {
  key: string;
  tone: "warning" | "positive" | "info" | "neutral";
  reason?: string;
} {
  if (history.reading && connected && enabled && present)
    return { key: "telegram.reading", tone: "info" };
  if (!history.lastReadAt && (!enabled || !history.stopReason))
    return { key: "telegram.unread", tone: "neutral" };
  const reason = !connected
    ? "telegram.disconnected"
    : !present
      ? "telegram.refusal.channelAbsent"
      : !enabled
        ? "telegram.refusal.channelDisabled"
        : history.stopReason
          ? errorKey(history.stopReason)
          : undefined;
  if (reason) return { key: "telegram.stopped", tone: "warning", reason };
  if (history.pendingHigh || !history.exhausted)
    return { key: "telegram.partial", tone: "info" };
  return { key: "telegram.current", tone: "positive" };
}

export type ChannelOption = Pick<Channel, "id" | "name">;
export type FileCounts = Record<
  | "missing"
  | "better"
  | "owned"
  | "unknown"
  | "ambiguous"
  | "incomplete"
  | "deleted",
  number
>;
export type Situation = Uppercase<keyof FileCounts>;
export function pagedSearchTerm(value: string, scope: "channels" | "files") {
  const term = value.trim();
  if (scope === "channels") return term || undefined;
  return Array.from(term).length >= 2 ? term : undefined;
}

export type FileFilters = {
  channelId?: string;
  kind?: string;
  situation?: Situation;
  search?: string;
};
export const identificationKeys: Readonly<Record<string, string>> = {
  FILENAME: "telegram.source.filename",
  CAPTION: "telegram.source.caption",
  BOTH: "telegram.source.both",
  ALBUM: "telegram.source.album",
  POSTER: "telegram.source.poster",
  CONFLICT: "telegram.source.conflict",
};

export type TelegramFile = {
  identificationSource: string | null;
  channelId: string;
  channelName: string;
  messageId: number;
  name: string;
  title: string | null;
  matchedTitle: string | null;
  year: number | null;
  season: number | null;
  episode: number | null;
  kind: string;
  totalSize: number;
  parts: number;
  resolution: string | null;
  situation: Situation;
};
