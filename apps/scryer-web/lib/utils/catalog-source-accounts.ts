export const MAX_CATALOG_SOURCE_ACCOUNTS = 50;
export const MAX_ACCOUNT_CONNECTIONS = 50;

const DAY_MS = 86_400_000;

export type CatalogAccountKind = "M3U_URL" | "XTREAM" | "FILE";

export type CatalogAccountTransferStatus = {
  activeTransfers: number;
  cooldownUntil?: string | null;
  cooldownReason?: string | null;
};

export type CatalogAccountSummaryItem = {
  hasUrl: boolean;
  enabled: boolean;
  expiresAt: string | null;
  providerStatus?: "ACTIVE" | "BLOCKED" | "EXPIRED" | "UNKNOWN" | null;
  providerConnections?: number | null;
  connections: number;
  transferStatus?: CatalogAccountTransferStatus;
};

export type CatalogAccount = CatalogAccountSummaryItem & {
  fileSize?: number | null;
  fileUploadedAt?: string | null;
  expiresOrigin?: "MANUAL" | "PROVIDER" | null;
  providerExpiresAt?: string | null;
  providerActiveConnections?: number | null;
  checkedAt?: string | null;
  checkReason?: string | null;
  id: string;
  label: string;
  kind: CatalogAccountKind;
};

/** Only the opaque, single-use ID can cross back into GraphQL. */
export type CatalogFileAnalysis = {
  movies: number;
  episodes: number;
  live: number;
  rejected: number;
  servers: number;
  serversCapped: boolean;
  convertible: boolean;
  added?: number;
  removed?: number;
  analysisId: string | null;
  reason: string | null;
};

export type CatalogAccountDraft = {
  key: string;
  saved: CatalogAccount | null;
  defaultLabel: string;
  label: string;
  kind: Exclude<CatalogAccountKind, "FILE"> | "M3U_FILE";
  fileAnalysis?: CatalogFileAnalysis;
  url: string;
  server: string;
  username: string;
  password: string;
  expiresLocal: string;
  /** The time chosen before the date field became empty while being retyped. */
  expiresTime?: string;
  /** The date field holds something the browser cannot read as a date. */
  expiresIncomplete?: boolean;
  connections: string;
  enabled: boolean;
  replacing: boolean;
  removing: boolean;
  checkErrorKey?: string;
  errorKey?: string;
  uncertain?: boolean;
};

export const EMPTY_ACCOUNT_ADDRESS = {
  fileAnalysis: undefined,
  url: "",
  server: "",
  username: "",
  password: "",
};

/** Keep typed addresses, but discard the single-use ID on every switch. */
export function accountKindPatch(
  row: CatalogAccountDraft,
  kind: CatalogAccountDraft["kind"],
) {
  return {
    kind,
    fileAnalysis: undefined,
    replacing: Boolean(row.saved?.hasUrl),
  };
}

export function accountFilePending(row: CatalogAccountDraft) {
  return (
    !row.removing &&
    !row.uncertain &&
    row.kind === "M3U_FILE" &&
    (row.saved?.kind !== "FILE" || row.replacing || !row.saved.hasUrl) &&
    !row.fileAnalysis?.analysisId
  );
}

export function newAccountDraft(
  key: string,
  defaultLabel: string,
  previous?: CatalogAccountDraft,
): CatalogAccountDraft {
  const kind = previous?.kind ?? "M3U_URL";
  return {
    key,
    saved: null,
    defaultLabel,
    label: "",
    kind,
    ...EMPTY_ACCOUNT_ADDRESS,
    server: kind === "XTREAM" ? (previous?.server ?? "") : "",
    expiresLocal: "",
    connections: "1",
    enabled: true,
    replacing: false,
    removing: false,
  };
}

/** A new account nobody has typed in yet: closing the form loses nothing. */
export function accountDraftBlank(row: CatalogAccountDraft): boolean {
  return (
    !row.saved &&
    !row.fileAnalysis &&
    !row.expiresIncomplete &&
    row.enabled &&
    row.connections === "1" &&
    ![
      row.label,
      row.url,
      row.server,
      row.username,
      row.password,
      row.expiresLocal,
    ].some(Boolean)
  );
}

function manualExpiration(account?: CatalogAccount | null) {
  return account?.expiresOrigin === "PROVIDER"
    ? null
    : (account?.expiresAt ?? null);
}

export function effectiveConnections(account: CatalogAccountSummaryItem) {
  return Math.min(
    account.connections,
    account.providerConnections ?? account.connections,
  );
}

export function draftFromAccount(
  account: CatalogAccount,
  defaultLabel = account.label,
): CatalogAccountDraft {
  return {
    ...newAccountDraft(account.id, defaultLabel),
    saved: account,
    label: account.label,
    kind: account.kind === "FILE" ? "M3U_FILE" : account.kind,
    expiresLocal: utcToLocalExpiration(manualExpiration(account)),
    connections: String(account.connections),
    enabled: account.enabled,
  };
}

export function addAccountDraft(
  rows: readonly CatalogAccountDraft[],
  key: string,
  defaultLabel: string,
): CatalogAccountDraft | null {
  const visible = rows.filter((row) => !row.removing);
  return visible.length >= MAX_CATALOG_SOURCE_ACCOUNTS
    ? null
    : newAccountDraft(key, defaultLabel, visible.at(-1));
}

export function utcToLocalExpiration(utc: string | null): string {
  if (!utc) return "";
  const date = new Date(utc);
  if (!Number.isFinite(date.getTime())) return "";
  const twoDigits = (value: number) => String(value).padStart(2, "0");
  return (
    `${String(date.getFullYear()).padStart(4, "0")}-${twoDigits(date.getMonth() + 1)}-${twoDigits(date.getDate())}` +
    `T${twoDigits(date.getHours())}:${twoDigits(date.getMinutes())}`
  );
}

/** undefined means invalid, null means the operator left or cleared the field. */
export function localExpirationToUtc(local: string): string | null | undefined {
  if (local === "") return null;
  const date = new Date(local);
  const utc = Number.isFinite(date.getTime()) ? date.toISOString() : null;
  return utc && utcToLocalExpiration(utc) === local ? utc : undefined;
}

/** A date alone means the account is good until the end of that day. */
export function expirationWithDate(
  { expiresLocal, expiresTime }: CatalogAccountDraft,
  date: string,
): Pick<CatalogAccountDraft, "expiresLocal" | "expiresTime"> {
  const time = expiresLocal.split("T")[1] || expiresTime;
  return {
    expiresLocal: date ? `${date}T${time || "23:59"}` : "",
    expiresTime: time,
  };
}

export function expirationWithTime(current: string, time: string): string {
  const date = current.split("T")[0];
  return date && time ? `${date}T${time}` : current;
}

export function accountDraftExpiration(row: CatalogAccountDraft) {
  if (row.expiresIncomplete) return undefined;
  const saved = manualExpiration(row.saved);
  return row.expiresLocal === utcToLocalExpiration(saved)
    ? saved
    : localExpirationToUtc(row.expiresLocal);
}

export function accountStatus(account: CatalogAccountSummaryItem, now: number) {
  const remaining = account.expiresAt
    ? Date.parse(account.expiresAt) - now
    : Infinity;
  const days = Math.ceil(remaining / DAY_MS);
  const state = !account.enabled
    ? "disabled"
    : account.providerStatus === "BLOCKED"
      ? "blocked"
      : account.providerStatus === "EXPIRED" || remaining <= 0
        ? "expired"
        : !account.hasUrl
          ? "missing"
          : days <= 3
            ? "expiring"
            : "active";
  const cooldownUntil = account.transferStatus?.cooldownUntil;
  return {
    state,
    days,
    activeTransfers: account.transferStatus?.activeTransfers ?? 0,
    waiting:
      (state === "active" || state === "expiring") &&
      Boolean(cooldownUntil && Date.parse(cooldownUntil) > now),
  } as const;
}

export function accountSummary(
  accounts: readonly CatalogAccountSummaryItem[],
  now: number,
) {
  const summary = {
    total: accounts.length,
    active: 0,
    expired: 0,
    expiring: 0,
    inUse: 0,
    capacity: 0,
  };
  for (const account of accounts) {
    const { state, days, activeTransfers } = accountStatus(account, now);
    if (state === "active" || state === "expiring") {
      summary.active += 1;
      summary.capacity += effectiveConnections(account);
    }
    // The source warning covers every saved subscription, even when disabled.
    if (account.providerStatus === "EXPIRED" || days <= 0) {
      summary.expired += 1;
    } else if (days <= 3) {
      summary.expiring += 1;
    }
    summary.inUse += activeTransfers;
  }
  return summary;
}

export type CatalogAccountInput = {
  label: string;
  kind: CatalogAccountKind;
  connections: number;
  enabled: boolean;
  expiresAt?: string | null;
  url?: string;
  analysisId?: string;
  xtream?: { server: string; username: string; password: string };
};

type AccountWrite =
  | { kind: "add"; input: CatalogAccountInput }
  | { kind: "update"; accountId: string; input: CatalogAccountInput }
  | { kind: "remove"; accountId: string };

type AccountChange =
  AccountWrite | { kind: "unchanged" } | { kind: "invalid"; errorKey: string };

export function accountChange(row: CatalogAccountDraft): AccountChange {
  const saved = row.saved;
  if (row.removing && saved) return { kind: "remove", accountId: saved.id };

  const connections = Number(row.connections);
  if (
    !Number.isInteger(connections) ||
    connections < 1 ||
    connections > MAX_ACCOUNT_CONNECTIONS
  ) {
    return {
      kind: "invalid",
      errorKey: "catalogSources.refusal.accountConnectionsInvalid",
    };
  }
  const expiresAt = accountDraftExpiration(row);
  if (expiresAt === undefined) {
    return {
      kind: "invalid",
      errorKey: "catalogSources.accounts.invalidExpiration",
    };
  }
  const input: CatalogAccountInput = {
    label: row.label.trim() || row.defaultLabel,
    kind:
      row.kind === "M3U_FILE"
        ? row.fileAnalysis?.convertible
          ? "XTREAM"
          : "FILE"
        : row.kind,
    connections,
    enabled: row.enabled,
  };
  if (expiresAt !== manualExpiration(saved)) input.expiresAt = expiresAt;
  const addressEntered =
    row.kind === "M3U_URL"
      ? row.url !== ""
      : row.server !== "" || row.username !== "" || row.password !== "";
  if (row.kind === "M3U_FILE") {
    if (accountFilePending(row)) {
      return {
        kind: "invalid",
        errorKey: "catalogSources.accounts.fileRequired",
      };
    }
    if (row.fileAnalysis?.analysisId)
      input.analysisId = row.fileAnalysis.analysisId;
  } else if (
    !saved ||
    row.replacing ||
    input.kind !== saved.kind ||
    addressEntered
  ) {
    if (row.kind === "M3U_URL") {
      if (!row.url.trim()) {
        return {
          kind: "invalid",
          errorKey: "catalogSources.refusal.urlRequired",
        };
      }
      input.url = row.url.trim();
    } else {
      const server = row.server.trim();
      if (!server || !row.username.trim() || !row.password.trim()) {
        return {
          kind: "invalid",
          errorKey: "catalogSources.refusal.accountInputInvalid",
        };
      }
      input.xtream = { server, username: row.username, password: row.password };
    }
  }
  if (!saved) return { kind: "add", input };
  if (
    input.label === saved.label &&
    input.kind === saved.kind &&
    input.enabled === saved.enabled &&
    input.connections === saved.connections &&
    input.expiresAt === undefined &&
    !input.url &&
    !input.xtream &&
    !input.analysisId
  ) {
    return { kind: "unchanged" };
  }
  return { kind: "update", accountId: saved.id, input };
}

export type AccountWriteResult =
  | { kind: "saved"; account: CatalogAccount }
  | { kind: "removed" }
  | { kind: "failed"; errorKey: string; uncertain?: boolean }
  | { kind: "stop"; errorKey?: string | null };

export async function saveAccountChanges(
  rows: readonly CatalogAccountDraft[],
  write: (
    row: CatalogAccountDraft,
    change: AccountWrite,
  ) => Promise<AccountWriteResult>,
): Promise<{ rows: CatalogAccountDraft[]; changed: boolean }> {
  const order = rows.map((_, index) => index);
  const results: Array<CatalogAccountDraft | null> = [...rows];
  let changed = false;
  // Removals release slots first. Serialize writes because they share a source revision.
  for (const index of [
    ...order.filter((i) => rows[i].removing),
    ...order.filter((i) => !rows[i].removing),
  ]) {
    const row = rows[index];
    if (row.uncertain) continue;
    const change = accountChange(row);
    if (change.kind === "unchanged") {
      results[index] = { ...row, errorKey: undefined };
      continue;
    }
    const result =
      change.kind === "invalid"
        ? {
            kind: "failed" as const,
            errorKey: change.errorKey,
            uncertain: false,
          }
        : // The server may have finished a write that broke here on its way back.
          await write(row, change).catch(() => ({
            kind: "failed" as const,
            errorKey: "catalogSources.accounts.unconfirmed",
            uncertain: true,
          }));
    if (result.kind === "stop" || result.kind === "failed") {
      const draft =
        result.errorKey === "catalogSources.refusal.fileAnalysisInvalid"
          ? { ...row, fileAnalysis: undefined }
          : row;
      if (result.kind === "stop") {
        results[index] = draft;
        break;
      }
      results[index] = {
        ...draft,
        errorKey: result.errorKey,
        uncertain: result.uncertain,
      };
    } else if (result.kind === "removed") {
      changed = true;
      results[index] = null;
    } else {
      changed = true;
      results[index] = {
        ...draftFromAccount(result.account, row.defaultLabel),
        key: row.key,
      };
    }
  }
  return { rows: results.filter((row) => row !== null), changed };
}
