import assert from "node:assert/strict";
import test from "node:test";

import type { DomainEvent } from "../reactive/domain-event-feed.ts";
import {
  catalogSyncAnswered,
  MAX_CATALOG_UNWATCHED_ENDS,
  catalogSyncStart,
  EMPTY_CATALOG_SYNC_WATCH,
  catalogSyncEventStep,
  catalogSyncPollStep,
  forgetCatalogSync,
  watchCatalogSync,
  MAX_CATALOG_UPLOAD_BYTES,
  type CatalogSource,
  catalogListView,
  catalogPageNumber,
  catalogPagerShown,
  catalogSourceInputFromDraft,
  catalogSyncSettlementFromEvent,
  catalogSyncSettlementFromLatest,
  catalogUploadSizeErrorKey,
  currentCatalogCursor,
  draftFromCatalogSource,
  emptyCatalogSourceDraft,
  firstCatalogPage,
  nextCatalogPage,
  previousCatalogPage,
} from "./catalog-sources.ts";

function source(overrides: Partial<CatalogSource> = {}): CatalogSource {
  return {
    id: "source-1",
    name: "Harbor lights",
    origin: "URL",
    hasUrl: true,
    enabled: true,
    syncIntervalSeconds: 86_400,
    nextSyncAt: null,
    lastSyncAt: null,
    lastSyncOutcome: null,
    lastSyncReason: null,
    lastSyncGeneration: null,
    lastSyncEntriesAccepted: null,
    lastSyncEntriesRejected: null,
    archivedAt: null,
    ...overrides,
  };
}

test("an upload up to 64 MiB is sent, and a larger or empty one is stopped first", () => {
  assert.equal(catalogUploadSizeErrorKey(1), null);
  assert.equal(catalogUploadSizeErrorKey(MAX_CATALOG_UPLOAD_BYTES), null);
  assert.equal(
    catalogUploadSizeErrorKey(MAX_CATALOG_UPLOAD_BYTES + 1),
    "catalogSources.uploadTooLarge",
  );
  assert.equal(catalogUploadSizeErrorKey(0), "catalogSources.uploadEmpty");
  assert.equal(MAX_CATALOG_UPLOAD_BYTES, 64 * 1024 * 1024);
});

test("editing a source never starts with its URL filled in", () => {
  const draft = draftFromCatalogSource(source({ hasUrl: true }));

  assert.equal(draft.url, "");
  assert.equal(draft.id, "source-1");
  assert.equal(draft.intervalHours, "24");
});

test("a blank URL while editing keeps the stored one", () => {
  const draft = draftFromCatalogSource(source());
  const result = catalogSourceInputFromDraft(draft);

  assert.equal(result.kind, "update");
  assert.ok(result.kind === "update" && !("url" in result.input));
});

test("a URL typed while editing replaces the stored one", () => {
  const draft = {
    ...draftFromCatalogSource(source()),
    url: " https://lists.example.invalid/new.m3u ",
  };
  const result = catalogSourceInputFromDraft(draft);

  assert.deepEqual(result, {
    kind: "update",
    input: {
      id: "source-1",
      name: "Harbor lights",
      url: "https://lists.example.invalid/new.m3u",
      syncIntervalSeconds: 86_400,
      enabled: true,
    },
  });
});

test("a new URL source needs a URL, and an upload source never sends one", () => {
  const urlDraft = { ...emptyCatalogSourceDraft(), name: "Harbor lights" };
  assert.deepEqual(catalogSourceInputFromDraft(urlDraft), {
    kind: "invalid",
    errorKey: "catalogSources.refusal.urlRequired",
  });

  const uploadDraft = {
    ...urlDraft,
    origin: "UPLOAD" as const,
    url: "https://lists.example.invalid/ignored.m3u",
  };
  assert.deepEqual(catalogSourceInputFromDraft(uploadDraft), {
    kind: "create",
    input: {
      name: "Harbor lights",
      origin: "UPLOAD",
      syncIntervalSeconds: 86_400,
      enabled: false,
    },
  });
});

test("the form refuses a blank name and an interval outside 1 hour to 30 days", () => {
  const draft = draftFromCatalogSource(source());

  assert.deepEqual(catalogSourceInputFromDraft({ ...draft, name: "  " }), {
    kind: "invalid",
    errorKey: "catalogSources.refusal.nameRequired",
  });
  for (const intervalHours of ["", "0.5", "721", "soon"]) {
    assert.deepEqual(catalogSourceInputFromDraft({ ...draft, intervalHours }), {
      kind: "invalid",
      errorKey: "catalogSources.refusal.intervalInvalid",
    });
  }
  const weekly = catalogSourceInputFromDraft({
    ...draft,
    intervalHours: "168",
  });
  assert.ok(
    weekly.kind === "update" && weekly.input.syncIntervalSeconds === 604_800,
  );
});

test("the list shows loading only before its first page, then rows or empty", () => {
  assert.equal(
    catalogListView({ loading: true, error: null, page: null }),
    "loading",
  );
  assert.equal(
    catalogListView({
      loading: false,
      error: null,
      page: { items: [], nextCursor: null },
    }),
    "empty",
  );
  assert.equal(
    catalogListView({
      loading: true,
      error: null,
      page: { items: [source()], nextCursor: null },
    }),
    "rows",
  );
});

test("a failed read shows its error, even over a page already shown", () => {
  assert.equal(
    catalogListView({ loading: false, error: "Load failed", page: null }),
    "error",
  );
  assert.equal(
    catalogListView({
      loading: false,
      error: "Load failed",
      page: { items: [source()], nextCursor: "c2" },
    }),
    "error",
  );
});

test("paging forward remembers each cursor so paging back returns to it", () => {
  let paging = firstCatalogPage();
  assert.equal(currentCatalogCursor(paging), null);
  assert.equal(catalogPageNumber(paging), 1);

  paging = nextCatalogPage(paging, "c2");
  paging = nextCatalogPage(paging, "c3");
  assert.equal(currentCatalogCursor(paging), "c3");
  assert.equal(catalogPageNumber(paging), 3);

  paging = previousCatalogPage(paging);
  assert.equal(currentCatalogCursor(paging), "c2");

  paging = previousCatalogPage(previousCatalogPage(paging));
  assert.equal(currentCatalogCursor(paging), null);
  assert.equal(catalogPageNumber(paging), 1);
});

test("the last page has no next page", () => {
  const paging = firstCatalogPage();
  assert.equal(nextCatalogPage(paging, null), paging);
});

function event(eventType: string, payloadJson: unknown): DomainEvent {
  return {
    sequence: 7,
    eventId: "event-7",
    eventType,
    titleId: null,
    facet: null,
    streamKind: "system",
    streamId: null,
    payloadJson,
  };
}

test("an empty page reached through a cursor keeps the pager, so the way back stays", () => {
  assert.equal(catalogPagerShown("empty", 2, null), true);
  assert.equal(catalogPagerShown("rows", 3, null), true);
  assert.equal(catalogPagerShown("rows", 1, "Harbor lights"), true);
  assert.equal(catalogPagerShown("empty", 1, null), false);
  assert.equal(catalogPagerShown("rows", 1, null), false);
  assert.equal(catalogPagerShown("loading", 2, null), false);
  assert.equal(catalogPagerShown("error", 2, null), false);
});

test("a sync event names the snapshot that ended and how", () => {
  assert.deepEqual(
    catalogSyncSettlementFromEvent(
      event("CATALOG_SOURCE_SYNC_FAILED", {
        type: "catalog_source_sync_failed",
        data: {
          source_id: "source-1",
          snapshot_id: "snapshot-3",
          generation: 3,
          reason: "CATALOG_SOURCE_FETCH_TIMEOUT",
        },
      }),
    ),
    {
      snapshotId: "snapshot-3",
      outcome: "FAILED",
      reason: "CATALOG_SOURCE_FETCH_TIMEOUT",
    },
  );
  assert.deepEqual(
    catalogSyncSettlementFromEvent(
      event("CATALOG_SOURCE_SNAPSHOT_ACTIVATED", {
        type: "catalog_source_snapshot_activated",
        data: {
          source_id: "source-1",
          snapshot_id: "snapshot-4",
          generation: 4,
          entries_accepted: 120,
          entries_rejected: 3,
        },
      }),
    ),
    {
      snapshotId: "snapshot-4",
      outcome: "ACTIVATED",
      reason: null,
    },
  );
});

test("other events and malformed payloads settle no sync", () => {
  assert.equal(
    catalogSyncSettlementFromEvent(
      event("CATALOG_SOURCE_CHANGED", {
        data: { source_id: "source-1", change: "edited" },
      }),
    ),
    null,
  );
  assert.equal(
    catalogSyncSettlementFromEvent(event("CATALOG_SOURCE_SYNC_FAILED", null)),
    null,
  );
});

test("the newest snapshot tells whether a started sync ended", () => {
  const latest = {
    id: "snapshot-3",
    status: "BUILDING" as const,
    failureReason: null,
  };

  assert.equal(
    catalogSyncSettlementFromLatest("snapshot-3", latest),
    "pending",
  );
  assert.deepEqual(
    catalogSyncSettlementFromLatest("snapshot-3", {
      ...latest,
      status: "FAILED",
      failureReason: "CATALOG_SOURCE_EMPTY",
    }),
    {
      snapshotId: "snapshot-3",
      outcome: "FAILED",
      reason: "CATALOG_SOURCE_EMPTY",
    },
  );
  assert.deepEqual(
    catalogSyncSettlementFromLatest("snapshot-3", {
      ...latest,
      status: "ACTIVE",
    }),
    {
      snapshotId: "snapshot-3",
      outcome: "ACTIVATED",
      reason: null,
    },
  );
  assert.equal(
    catalogSyncSettlementFromLatest("snapshot-3", { ...latest, id: "snap-4" }),
    "unknown",
  );
  assert.equal(catalogSyncSettlementFromLatest("snapshot-3", null), "unknown");
});

const syncOfA = { sourceId: "source-1", snapshotId: "snap-a", name: "Harbor" };
const syncOfB = { sourceId: "source-1", snapshotId: "snap-b", name: "Harbor" };

function failedSettlement(snapshotId: string) {
  return {
    snapshotId,
    outcome: "FAILED" as const,
    reason: "CATALOG_SOURCE_EMPTY",
  };
}

test("a late answer about sync A does not end sync B of the same source", () => {
  // The stream ended A, then B started while a poll about A was under way.
  const ended = catalogSyncEventStep(
    watchCatalogSync(EMPTY_CATALOG_SYNC_WATCH, syncOfA),
    failedSettlement("snap-a"),
  );
  assert.deepEqual(ended.ended, syncOfA);
  const watching = watchCatalogSync(ended.watch, syncOfB);

  const lateAnswer = catalogSyncPollStep(
    watching,
    "snap-a",
    failedSettlement("snap-a"),
  );
  assert.equal(lateAnswer.ended, null);
  assert.equal(lateAnswer.read, false);
  assert.deepEqual(lateAnswer.watch.bySource.get("source-1"), syncOfB);

  const unknownAnswer = catalogSyncPollStep(watching, "snap-a", "unknown");
  assert.deepEqual(unknownAnswer.watch.bySource.get("source-1"), syncOfB);
});

test("the stream and a poll that both see a sync end read the page once", () => {
  const watching = watchCatalogSync(EMPTY_CATALOG_SYNC_WATCH, syncOfA);

  const streamFirst = catalogSyncEventStep(
    watching,
    failedSettlement("snap-a"),
  );
  const thenPoll = catalogSyncPollStep(
    streamFirst.watch,
    "snap-a",
    failedSettlement("snap-a"),
  );
  assert.deepEqual(
    [streamFirst.read, thenPoll.read],
    [true, false],
    "stream first",
  );

  const pollFirst = catalogSyncPollStep(
    watching,
    "snap-a",
    failedSettlement("snap-a"),
  );
  const thenStream = catalogSyncEventStep(
    pollFirst.watch,
    failedSettlement("snap-a"),
  );
  assert.deepEqual(
    [pollFirst.read, thenStream.read],
    [true, false],
    "poll first",
  );
  assert.deepEqual(pollFirst.ended, syncOfA);
  assert.equal(thenStream.ended, null);
  assert.equal(thenStream.watch.readByPoll.size, 0);
});

test("the end of another session's sync still reads the page", () => {
  const step = catalogSyncEventStep(
    watchCatalogSync(EMPTY_CATALOG_SYNC_WATCH, syncOfA),
    failedSettlement("snap-elsewhere"),
  );
  assert.equal(step.read, true);
  assert.equal(step.ended, null);
  assert.deepEqual(step.watch.bySource.get("source-1"), syncOfA);
});

test("a sync still building, or a forgotten source, ends nothing", () => {
  const watching = watchCatalogSync(EMPTY_CATALOG_SYNC_WATCH, syncOfA);
  const building = catalogSyncPollStep(watching, "snap-a", "pending");
  assert.equal(building.read, false);
  assert.equal(building.watch, watching);

  const forgotten = forgetCatalogSync(watching, "source-1");
  assert.equal(forgotten.bySource.size, 0);
  assert.equal(
    catalogSyncPollStep(forgotten, "snap-a", failedSettlement("snap-a")).read,
    false,
  );
});

test("a sync that ends before its mutation answers is not waited on, and its end is told once", () => {
  // The terminal event arrives first: it reads the page, as any sync end.
  const event = catalogSyncEventStep(
    EMPTY_CATALOG_SYNC_WATCH,
    failedSettlement("snap-a"),
  );
  assert.equal(event.read, true);
  assert.equal(event.ended, null);

  // Then the mutation answers with that snapshot.
  const start = catalogSyncStart(event.watch, syncOfA);
  assert.deepEqual(start.ended, failedSettlement("snap-a"));
  assert.equal(start.watch.bySource.size, 0, "nothing is waited on");
  assert.equal(start.watch.endedUnwatched.size, 0);

  // A later answer about it, from a poll, finds nothing to end or read.
  const poll = catalogSyncPollStep(
    start.watch,
    "snap-a",
    failedSettlement("snap-a"),
  );
  assert.equal(poll.read, false);
});

test("a sync whose end has not come is waited on from its start", () => {
  const start = catalogSyncStart(EMPTY_CATALOG_SYNC_WATCH, syncOfA);
  assert.equal(start.ended, null);
  assert.deepEqual(start.watch.bySource.get("source-1"), syncOfA);
});

test("only the most recent unwatched sync ends are remembered", () => {
  let watch = EMPTY_CATALOG_SYNC_WATCH;
  for (let index = 0; index <= MAX_CATALOG_UNWATCHED_ENDS; index += 1) {
    watch = catalogSyncEventStep(
      watch,
      failedSettlement(`snap-${index}`),
    ).watch;
  }
  assert.equal(watch.endedUnwatched.size, MAX_CATALOG_UNWATCHED_ENDS);
  assert.equal(watch.endedUnwatched.has("snap-0"), false);
  assert.equal(
    watch.endedUnwatched.has(`snap-${MAX_CATALOG_UNWATCHED_ENDS}`),
    true,
  );
});

test("the answer of a sync is followed, told as ended, or ignored once the screen is gone", () => {
  assert.equal(
    catalogSyncAnswered(false, EMPTY_CATALOG_SYNC_WATCH, syncOfA).kind,
    "follow",
  );
  const ended = catalogSyncEventStep(
    EMPTY_CATALOG_SYNC_WATCH,
    failedSettlement("snap-a"),
  ).watch;
  assert.equal(catalogSyncAnswered(false, ended, syncOfA).kind, "ended");
  assert.deepEqual(catalogSyncAnswered(true, ended, syncOfA), {
    kind: "ignored",
  });
});
