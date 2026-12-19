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

/** A sync this page started and still waits on. */
export type CatalogTrackedSync = {
  sourceId: string;
  snapshotId: string;
  name: string;
};

/**
 * The syncs this page waits on. A source runs one sync at a time, so they are
 * kept by source, but a sync only ends by its own snapshot: a late answer
 * about an earlier snapshot of the same source never ends the newer one.
 */
export type CatalogSyncWatch = {
  bySource: ReadonlyMap<string, CatalogTrackedSync>;
  /**
   * Snapshots whose end a poll saw first and read the page for. Their live
   * event, when it comes, needs no read of its own.
   */
  readByPoll: ReadonlySet<string>;
  /**
   * Recent sync ends whose snapshot was not waited on. A sync this page
   * starts can end before its mutation answers; its start then finds the end
   * here instead of waiting on a snapshot that is already over.
   */
  endedUnwatched: ReadonlyMap<string, CatalogSyncSettlement>;
};

export const EMPTY_CATALOG_SYNC_WATCH: CatalogSyncWatch = {
  bySource: new Map(),
  readByPoll: new Set(),
  endedUnwatched: new Map(),
};

/**
 * How many unwatched sync ends are remembered; older ones are dropped. The
 * ends of other sources' syncs fill this memory too, and an instance holds
 * at most 100 sources (`MAX_SOURCES` in the catalog sources domain), so
 * even if every other source ended a sync between this page's sync ending
 * and its mutation answering, that end is still here.
 */
export const MAX_CATALOG_UNWATCHED_ENDS = 256;

export function watchCatalogSync(
  watch: CatalogSyncWatch,
  sync: CatalogTrackedSync,
): CatalogSyncWatch {
  const bySource = new Map(watch.bySource);
  bySource.set(sync.sourceId, sync);
  return { ...watch, bySource };
}

/**
 * A sync this page started, as its mutation answered. When its end already
 * came, nothing is waited on and the end is returned instead, so the screen
 * says how it ended without reading anything more: the end already asked
 * for the read of the page.
 */
export function catalogSyncStart(
  watch: CatalogSyncWatch,
  sync: CatalogTrackedSync,
): { watch: CatalogSyncWatch; ended: CatalogSyncSettlement | null } {
  const ended = watch.endedUnwatched.get(sync.snapshotId) ?? null;
  if (ended === null) {
    return { watch: watchCatalogSync(watch, sync), ended: null };
  }
  const endedUnwatched = new Map(watch.endedUnwatched);
  endedUnwatched.delete(sync.snapshotId);
  return { watch: { ...watch, endedUnwatched }, ended };
}

/** What to do with the answer of a sync or upload this page started. */
export type CatalogSyncAnswer =
  | { kind: "ignored" }
  | {
      kind: "ended";
      watch: CatalogSyncWatch;
      settlement: CatalogSyncSettlement;
    }
  | { kind: "follow"; watch: CatalogSyncWatch };

/**
 * The answer of a sync or upload this page started. A screen already gone
 * ignores it, so nothing is followed or polled; a sync whose end already
 * came is only told; any other is followed until it ends.
 */
export function catalogSyncAnswered(
  screenGone: boolean,
  watch: CatalogSyncWatch,
  sync: CatalogTrackedSync,
): CatalogSyncAnswer {
  if (screenGone) return { kind: "ignored" };
  const start = catalogSyncStart(watch, sync);
  return start.ended
    ? { kind: "ended", watch: start.watch, settlement: start.ended }
    : { kind: "follow", watch: start.watch };
}

/** Stops waiting on a source's sync, as when the source is archived. */
export function forgetCatalogSync(
  watch: CatalogSyncWatch,
  sourceId: string,
): CatalogSyncWatch {
  if (!watch.bySource.has(sourceId)) return watch;
  const bySource = new Map(watch.bySource);
  bySource.delete(sourceId);
  return { ...watch, bySource };
}

/** What one piece of news about a sync changes. */
export type CatalogSyncStep = {
  watch: CatalogSyncWatch;
  /** The sync of this page it ended, if any. */
  ended: CatalogTrackedSync | null;
  /** Whether the page has to be read to show it. */
  read: boolean;
};

function withoutSnapshot(
  watch: CatalogSyncWatch,
  snapshotId: string,
): {
  bySource: Map<string, CatalogTrackedSync>;
  ended: CatalogTrackedSync | null;
} {
  let ended: CatalogTrackedSync | null = null;
  const bySource = new Map(watch.bySource);
  for (const [sourceId, sync] of watch.bySource) {
    if (sync.snapshotId === snapshotId) {
      ended = sync;
      bySource.delete(sourceId);
    }
  }
  return { bySource, ended };
}

/**
 * A live event said a sync ended. Any sync's end changes its source's row,
 * so the page is read, unless a poll already saw this end and read it.
 */
export function catalogSyncEventStep(
  watch: CatalogSyncWatch,
  settlement: CatalogSyncSettlement,
): CatalogSyncStep {
  if (watch.readByPoll.has(settlement.snapshotId)) {
    const readByPoll = new Set(watch.readByPoll);
    readByPoll.delete(settlement.snapshotId);
    return { watch: { ...watch, readByPoll }, ended: null, read: false };
  }
  const { bySource, ended } = withoutSnapshot(watch, settlement.snapshotId);
  if (ended !== null) {
    return { watch: { ...watch, bySource }, ended, read: true };
  }
  const endedUnwatched = new Map(watch.endedUnwatched);
  endedUnwatched.delete(settlement.snapshotId);
  endedUnwatched.set(settlement.snapshotId, settlement);
  for (const snapshotId of endedUnwatched.keys()) {
    if (endedUnwatched.size <= MAX_CATALOG_UNWATCHED_ENDS) break;
    endedUnwatched.delete(snapshotId);
  }
  return { watch: { ...watch, endedUnwatched }, ended: null, read: true };
}

/**
 * A poll answered about the snapshot it asked for. Only a sync still waited
 * on under that snapshot ends; an answer the live event already settled, or
 * one about an earlier snapshot, changes nothing.
 */
export function catalogSyncPollStep(
  watch: CatalogSyncWatch,
  snapshotId: string,
  answer: CatalogSyncSettlement | "pending" | "unknown",
): CatalogSyncStep {
  if (answer === "pending") return { watch, ended: null, read: false };
  const { bySource, ended } = withoutSnapshot(watch, snapshotId);
  if (ended === null) return { watch, ended: null, read: false };
  const readByPoll = new Set(watch.readByPoll);
  readByPoll.add(snapshotId);
  return { watch: { ...watch, bySource, readByPoll }, ended, read: true };
}
