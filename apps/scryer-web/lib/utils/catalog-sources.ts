import type { DomainEvent } from "../reactive/domain-event-feed.ts";

// Rules of Settings > Catalog sources that hold without a screen: the form,
// the upload limit, paging and how a started sync is known to have ended.

export type CatalogSourceOrigin = "URL" | "UPLOAD";
export type CatalogSyncOutcome = "ACTIVATED" | "FAILED";
export type CatalogSnapshotStatus =
  "BUILDING" | "ACTIVE" | "SUPERSEDED" | "FAILED";
export type CatalogSyncTrigger = "SCHEDULE" | "MANUAL" | "UPLOAD";

/** A catalog source as the screen reads it. The URL never comes back. */
export type CatalogSource = {
  id: string;
  name: string;
  origin: CatalogSourceOrigin;
  hasUrl: boolean;
  enabled: boolean;
  syncIntervalSeconds: number;
  nextSyncAt: string | null;
  lastSyncAt: string | null;
  lastSyncOutcome: CatalogSyncOutcome | null;
  lastSyncReason: string | null;
  lastSyncGeneration: number | null;
  lastSyncEntriesAccepted: number | null;
  lastSyncEntriesRejected: number | null;
  archivedAt: string | null;
};

export type CatalogSnapshot = {
  id: string;
  generation: number;
  status: CatalogSnapshotStatus;
  trigger: CatalogSyncTrigger;
  failureReason: string | null;
  entriesRead: number;
  entriesAccepted: number;
  entriesRejected: number;
  duplicateEntries: number;
  startedAt: string;
};

export type CatalogPage<T> = { items: T[]; nextCursor: string | null };

export const CATALOG_SOURCE_PAGE_SIZE = 25;
export const CATALOG_SNAPSHOT_PAGE_SIZE = 20;

/** The largest list an upload may carry; the server refuses anything above. */
export const MAX_CATALOG_UPLOAD_BYTES = 64 * 1024 * 1024;

/** Why a chosen file cannot be sent, or null when it can. */
export function catalogUploadSizeErrorKey(sizeBytes: number): string | null {
  if (!Number.isFinite(sizeBytes) || sizeBytes <= 0) {
    return "catalogSources.uploadEmpty";
  }
  return sizeBytes > MAX_CATALOG_UPLOAD_BYTES
    ? "catalogSources.uploadTooLarge"
    : null;
}

const SECONDS_PER_HOUR = 3_600;
const MIN_INTERVAL_HOURS = 1;
const MAX_INTERVAL_HOURS = 720;
const DEFAULT_INTERVAL_HOURS = 24;

/**
 * What the form holds. `url` is what the operator typed in this session:
 * it starts empty, also when editing a source that has a URL, because the
 * server never returns it.
 */
export type CatalogSourceDraft = {
  id: string | null;
  name: string;
  origin: CatalogSourceOrigin;
  url: string;
  intervalHours: string;
  enabled: boolean;
};

export function emptyCatalogSourceDraft(): CatalogSourceDraft {
  return {
    id: null,
    name: "",
    origin: "URL",
    url: "",
    intervalHours: String(DEFAULT_INTERVAL_HOURS),
    enabled: true,
  };
}

export function draftFromCatalogSource(
  source: CatalogSource,
): CatalogSourceDraft {
  return {
    id: source.id,
    name: source.name,
    origin: source.origin,
    url: "",
    intervalHours: String(source.syncIntervalSeconds / SECONDS_PER_HOUR),
    enabled: source.origin === "URL" && source.enabled,
  };
}

export type CreateCatalogSourceInput = {
  name: string;
  origin: CatalogSourceOrigin;
  url?: string;
  syncIntervalSeconds: number;
  enabled: boolean;
};

export type UpdateCatalogSourceInput = {
  id: string;
  name: string;
  url?: string;
  syncIntervalSeconds: number;
  enabled: boolean;
};

export type CatalogSourceInputResult =
  | { kind: "create"; input: CreateCatalogSourceInput }
  | { kind: "update"; input: UpdateCatalogSourceInput }
  | { kind: "invalid"; errorKey: string };

/**
 * The mutation input for a draft, or the reason it cannot be sent. The checks
 * repeat the server's cheap ones so the form answers at once; the server
 * still decides. A blank URL while editing keeps the stored one: the input
 * leaves `url` out, which is how the API keeps it.
 */
export function catalogSourceInputFromDraft(
  draft: CatalogSourceDraft,
): CatalogSourceInputResult {
  const name = draft.name.trim();
  if (name === "") {
    return { kind: "invalid", errorKey: "catalogSources.refusal.nameRequired" };
  }
  const hours = Number(draft.intervalHours.trim().replace(",", "."));
  if (
    draft.intervalHours.trim() === "" ||
    !Number.isFinite(hours) ||
    hours < MIN_INTERVAL_HOURS ||
    hours > MAX_INTERVAL_HOURS
  ) {
    return {
      kind: "invalid",
      errorKey: "catalogSources.refusal.intervalInvalid",
    };
  }
  const syncIntervalSeconds = Math.round(hours * SECONDS_PER_HOUR);
  const url = draft.url.trim();
  const isUrlSource = draft.origin === "URL";
  const enabled = isUrlSource && draft.enabled;

  if (draft.id === null) {
    if (isUrlSource && url === "") {
      return {
        kind: "invalid",
        errorKey: "catalogSources.refusal.urlRequired",
      };
    }
    return {
      kind: "create",
      input: {
        name,
        origin: draft.origin,
        ...(isUrlSource ? { url } : {}),
        syncIntervalSeconds,
        enabled,
      },
    };
  }
  return {
    kind: "update",
    input: {
      id: draft.id,
      name,
      ...(isUrlSource && url !== "" ? { url } : {}),
      syncIntervalSeconds,
      enabled,
    },
  };
}

/**
 * Pages are reached by the cursors the server hands out, so going back means
 * remembering the cursor each earlier page was read with. The first page has
 * no cursor.
 */
export type CatalogPaging = { cursors: Array<string | null> };

export function firstCatalogPage(): CatalogPaging {
  return { cursors: [null] };
}

export function currentCatalogCursor(paging: CatalogPaging): string | null {
  return paging.cursors[paging.cursors.length - 1] ?? null;
}

export function catalogPageNumber(paging: CatalogPaging): number {
  return paging.cursors.length;
}

export function nextCatalogPage(
  paging: CatalogPaging,
  nextCursor: string | null,
): CatalogPaging {
  return nextCursor === null
    ? paging
    : { cursors: [...paging.cursors, nextCursor] };
}

export function previousCatalogPage(paging: CatalogPaging): CatalogPaging {
  return paging.cursors.length <= 1
    ? paging
    : { cursors: paging.cursors.slice(0, -1) };
}

export type CatalogListLoad<T> = {
  loading: boolean;
  error: string | null;
  page: CatalogPage<T> | null;
};

export type CatalogListView = "loading" | "error" | "empty" | "rows";

/**
 * Which of its states a paged list shows. A reload keeps the page on screen
 * while it runs, so only the first read shows the loading state; a failed
 * read shows its error instead of rows that may be stale.
 */
export function catalogListView<T>(load: CatalogListLoad<T>): CatalogListView {
  if (load.error !== null) return "error";
  if (load.page === null) return "loading";
  return load.page.items.length === 0 ? "empty" : "rows";
}

/**
 * Whether a paged list shows its pager: with rows, and also on an empty page
 * reached through a cursor (the last full page hands out a cursor to a page
 * with nothing on it), so the way back is never hidden.
 */
export function catalogPagerShown(
  view: CatalogListView,
  pageNumber: number,
  nextCursor: string | null,
): boolean {
  if (view !== "rows" && view !== "empty") return false;
  return pageNumber > 1 || nextCursor !== null;
}

/** The live events after which the source list may read differently. */
export const CATALOG_SOURCE_EVENT_TYPES = [
  "CATALOG_SOURCE_CHANGED",
  "CATALOG_SOURCE_SNAPSHOT_ACTIVATED",
  "CATALOG_SOURCE_SYNC_FAILED",
] as const;

export type CatalogSyncSettlement = {
  snapshotId: string;
  outcome: CatalogSyncOutcome;
  reason: string | null;
};

function recordOf(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null
    ? (value as Record<string, unknown>)
    : null;
}

/**
 * The sync an event says ended, if it is one. The payload holds ids, counts
 * and codes only (`{ type, data: { snapshot_id, ... } }`).
 */
export function catalogSyncSettlementFromEvent(
  event: DomainEvent,
): CatalogSyncSettlement | null {
  const outcome: CatalogSyncOutcome | null =
    event.eventType === "CATALOG_SOURCE_SNAPSHOT_ACTIVATED"
      ? "ACTIVATED"
      : event.eventType === "CATALOG_SOURCE_SYNC_FAILED"
        ? "FAILED"
        : null;
  const data = recordOf(recordOf(event.payloadJson)?.data);
  if (outcome === null || data === null) return null;
  const snapshotId = data.snapshot_id;
  if (typeof snapshotId !== "string" || snapshotId === "") return null;
  return {
    snapshotId,
    outcome,
    reason: typeof data.reason === "string" ? data.reason : null,
  };
}

export type CatalogLatestSnapshot = {
  id: string;
  status: CatalogSnapshotStatus;
  failureReason: string | null;
};

/**
 * How a started sync ended, read from the source's newest snapshot when the
 * live event did not arrive. A snapshot still building has not ended. A
 * newer snapshot means this one ended, but not how; so does a snapshot that
 * is gone.
 */
export function catalogSyncSettlementFromLatest(
  snapshotId: string,
  latest: CatalogLatestSnapshot | null,
): CatalogSyncSettlement | "pending" | "unknown" {
  if (latest === null || latest.id !== snapshotId) return "unknown";
  if (latest.status === "BUILDING") return "pending";
  const activated =
    latest.status === "ACTIVE" || latest.status === "SUPERSEDED";
  return {
    snapshotId,
    outcome: activated ? "ACTIVATED" : "FAILED",
    reason: activated ? null : latest.failureReason,
  };
}
