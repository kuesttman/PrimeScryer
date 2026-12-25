import assert from "node:assert/strict";
import { test } from "node:test";

import {
  OPS_CATALOG_SOURCES_LIMIT,
  OPS_FAILED_JOBS_LIMIT,
  OPS_STALL_AFTER_MS,
  buildOpsCoverage,
  buildOpsQueue,
  buildOpsRunning,
  opsAttention,
  opsCatalogFromPage,
  opsIdentifiedPercent,
  opsReads,
  opsScanCountsAreAPart,
  type OpsActiveRun,
  type OpsActivityData,
  type OpsInput,
  type OpsSystemData,
} from "./operations-center.ts";

const NOW = Date.parse("2026-12-25T10:00:00Z");
const everyFacet = () => true;

function activity(patch: Partial<OpsActivityData> = {}): OpsActivityData {
  return { activeJobRuns: [], failedJobRuns: [], ...patch };
}

function system(patch: Partial<OpsSystemData> = {}): OpsSystemData {
  return { services: [], latestJobRuns: [], completedScanRuns: [], ...patch };
}

function input(patch: Partial<OpsInput> = {}): OpsInput {
  return {
    attention: {
      pendingImports: { movie: 0, series: 0, anime: 0 },
      pendingRequests: 0,
      manualImports: 0,
    },
    activity: activity(),
    system: system(),
    storage: [],
    catalog: { sources: [], capped: false },
    isFacetVisible: everyFacet,
    ...patch,
  };
}

function run(patch: Partial<OpsActiveRun>): OpsActiveRun {
  return {
    id: "run",
    jobKey: "LIBRARY_SCAN_MOVIES",
    displayName: "Library Scan: Movies",
    status: "RUNNING",
    startedAt: "2026-12-25T09:55:00Z",
    longRunning: false,
    progress: null,
    libraryScanProgress: null,
    ...patch,
  };
}

test("a quiet instance has an empty queue", () => {
  assert.deepEqual(buildOpsQueue(input()), []);
});

test("broken things lead, then decisions, each with its own count", () => {
  const queue = buildOpsQueue(
    input({
      attention: {
        pendingImports: { movie: 130, series: 22, anime: 33 },
        pendingRequests: 4,
        manualImports: 2,
      },
      activity: activity({
        activeJobRuns: [run({ id: "p", status: "PAUSED" })],
        failedJobRuns: [
          {
            id: "f1",
            jobKey: "ARTWORK_ENCODING",
            displayName: "Artwork Encoding",
            completedAt: "2026-12-21T08:56:01Z",
          },
        ],
      }),
      system: system({
        services: [
          { key: "TITLE_HYDRATION", state: "FAILING" },
          { key: "WANTED_WALK", state: "IDLE" },
        ],
        latestJobRuns: [
          {
            jobKey: "BACKGROUND_LIBRARY_REFRESH_ANIME",
            status: "FAILED",
            startedAt: "2026-12-25T08:00:00Z",
            completedAt: "2026-12-25T08:01:00Z",
          },
        ],
      }),
      storage: [
        { path: "/media/a", facet: "ANIME", totalBytes: 10 },
        { path: "/media/b", facet: "MOVIE", totalBytes: null },
      ],
      catalog: {
        capped: false,
        sources: [
          {
            id: "s1",
            name: "Main list",
            lastSyncAt: "2026-12-23T10:00:00Z",
            lastSyncOutcome: "FAILED",
            comparison: {
              status: "COMPLETE",
              counts: { uncertain: 412, total: 48210 },
            },
          },
        ],
      },
    }),
  );

  assert.deepEqual(
    queue.map((item) => [item.severity, item.kind, item.count]),
    [
      ["broken", "servicesFailing", 1],
      ["broken", "rootsUnreachable", 1],
      ["broken", "sourcesFailing", 1],
      ["broken", "scansFailed", 1],
      ["broken", "jobsFailed", 1],
      ["waiting", "jobsPaused", 1],
      ["waiting", "manualImports", 2],
      ["waiting", "requests", 4],
      ["waiting", "pendingImports", 130],
      ["waiting", "pendingImports", 33],
      ["waiting", "pendingImports", 22],
      ["waiting", "uncertainOffers", 412],
    ],
  );
  const offers = queue.at(-1);
  assert.equal(offers?.total, 48210);
  assert.deepEqual(offers?.subjects, [{ type: "source", name: "Main list" }]);
  assert.deepEqual(queue[1]?.subjects, [{ type: "path", path: "/media/b" }]);
  assert.deepEqual(queue[3]?.subjects, [{ type: "facet", facet: "ANIME" }]);
  assert.equal(queue[4]?.since, "2026-12-21T08:56:01Z");
});

test("a hidden facet leaves the queue and the coverage", () => {
  const visible = (facet: string) => facet !== "ANIME";
  const queue = buildOpsQueue(
    input({
      attention: {
        pendingImports: { movie: 0, series: 0, anime: 33 },
        pendingRequests: 0,
        manualImports: 0,
      },
      system: system({
        latestJobRuns: [
          {
            jobKey: "LIBRARY_SCAN_ANIME",
            status: "FAILED",
            startedAt: "2026-12-25T08:00:00Z",
            completedAt: null,
          },
        ],
      }),
      isFacetVisible: visible,
    }),
  );
  assert.deepEqual(queue, []);
});

test("a part that was not read adds nothing and breaks nothing", () => {
  const queue = buildOpsQueue(
    input({
      activity: null,
      system: null,
      storage: null,
      catalog: null,
      attention: {
        pendingImports: { movie: 1, series: 0, anime: 0 },
        pendingRequests: 0,
        manualImports: 0,
      },
    }),
  );
  assert.deepEqual(
    queue.map((item) => item.kind),
    ["pendingImports"],
  );
  assert.deepEqual(buildOpsQueue(input({ attention: null })), []);
});

test("a full page of failed jobs is a floor, not a total", () => {
  const failedJobRuns = Array.from(
    { length: OPS_FAILED_JOBS_LIMIT },
    (_, index) => ({
      id: `f${index}`,
      jobKey: "ARTWORK_ENCODING",
      displayName: "Artwork Encoding",
      completedAt: `2026-12-2${index % 5}T08:00:00Z`,
    }),
  );
  const [item] = buildOpsQueue(
    input({ activity: activity({ failedJobRuns }) }),
  );
  assert.equal(item?.count, OPS_FAILED_JOBS_LIMIT - 1);
  assert.equal(item?.capped, true);
  assert.equal(item?.subjects.length, 1);
});

test("a failed scan stops counting once a later scan of the facet succeeds", () => {
  const queue = buildOpsQueue(
    input({
      system: system({
        latestJobRuns: [
          {
            jobKey: "LIBRARY_SCAN_SERIES",
            status: "FAILED",
            startedAt: "2026-12-24T08:00:00Z",
            completedAt: "2026-12-24T08:01:00Z",
          },
          {
            jobKey: "BACKGROUND_LIBRARY_REFRESH_SERIES",
            status: "COMPLETED",
            startedAt: "2026-12-25T08:00:00Z",
            completedAt: "2026-12-25T08:01:00Z",
          },
        ],
      }),
    }),
  );
  assert.deepEqual(queue, []);
});

test("a source whose comparison failed counts as failing; one still comparing has no offers row", () => {
  const queue = buildOpsQueue(
    input({
      catalog: {
        capped: false,
        sources: [
          {
            id: "a",
            name: "A",
            lastSyncAt: null,
            lastSyncOutcome: "ACTIVATED",
            comparison: { status: "FAILED", counts: null },
          },
          {
            id: "b",
            name: "B",
            lastSyncAt: null,
            lastSyncOutcome: "ACTIVATED",
            comparison: { status: "RUNNING", counts: null },
          },
          {
            id: "c",
            name: "C",
            lastSyncAt: null,
            lastSyncOutcome: null,
            comparison: null,
          },
        ],
      },
    }),
  );
  assert.deepEqual(
    queue.map((item) => [item.kind, item.count, item.subjects]),
    [["sourcesFailing", 1, [{ type: "source", name: "A" }]]],
  );
});

test("running splits active, queued and paused runs and caps the list", () => {
  const active = [
    run({ id: "a", startedAt: "2026-12-25T09:59:00Z" }),
    run({
      id: "b",
      longRunning: true,
      startedAt: "2026-12-25T09:00:00Z",
      progress: { done: 6120, total: 10704 },
    }),
    run({ id: "c", status: "QUEUED" }),
    run({ id: "d", status: "PAUSED" }),
    run({ id: "e", status: "DISCOVERING" }),
    run({ id: "f" }),
    run({ id: "g" }),
  ];
  const running = buildOpsRunning(
    activity({ activeJobRuns: active }),
    system({
      services: [
        { key: "A", state: "IDLE" },
        { key: "B", state: "FAILING" },
      ],
    }),
    [
      { path: "/a", facet: "MOVIE", totalBytes: 1 },
      { path: "/b", facet: "MOVIE", totalBytes: null },
    ],
    NOW,
  );
  assert.deepEqual(
    running.runs.map((entry) => entry.id),
    ["b", "a", "e", "f"],
  );
  assert.equal(running.moreRuns, 1);
  assert.equal(running.queued, 1);
  assert.deepEqual(running.runs[0]?.progress, { done: 6120, total: 10704 });
  assert.deepEqual(running.services, { total: 2, failing: 1 });
  assert.deepEqual(running.roots, { total: 2, unreachable: 1 });
});

test("running reports nothing it was not given", () => {
  const running = buildOpsRunning(null, null, null, NOW);
  assert.deepEqual(running, {
    runs: [],
    moreRuns: 0,
    queued: 0,
    services: null,
    roots: null,
  });
});

test("a scan is stalled only after its progress stops for the whole window", () => {
  const fresh = new Date(NOW - OPS_STALL_AFTER_MS + 1000).toISOString();
  const old = new Date(NOW - OPS_STALL_AFTER_MS - 1000).toISOString();
  const running = buildOpsRunning(
    activity({
      activeJobRuns: [
        run({ id: "fresh", libraryScanProgress: { updatedAt: fresh } }),
        run({ id: "old", libraryScanProgress: { updatedAt: old } }),
        run({ id: "none" }),
      ],
    }),
    null,
    null,
    NOW,
  );
  assert.deepEqual(
    running.runs.map((entry) => [entry.id, entry.stalledSince]),
    [
      ["fresh", null],
      ["old", old],
      ["none", null],
    ],
  );
});

test("progress without a usable total is not shown as a fraction", () => {
  const running = buildOpsRunning(
    activity({
      activeJobRuns: [
        run({ id: "a", progress: { done: 5, total: null } }),
        run({ id: "b", progress: { done: 5, total: 0 } }),
        run({ id: "c", progress: { done: 12, total: 10 } }),
      ],
    }),
    null,
    null,
    NOW,
  );
  assert.deepEqual(
    running.runs.map((entry) => entry.progress),
    [null, null, { done: 10, total: 10 }],
  );
});

test("coverage reads the newest finished scan of each visible facet", () => {
  const coverage = buildOpsCoverage(
    system({
      completedScanRuns: [
        {
          jobKey: "LIBRARY_SCAN_MOVIES",
          completedAt: "2026-12-20T09:00:00Z",
          summaryJson: { scanned: 5, unmatched: 5 },
        },
        {
          jobKey: "BACKGROUND_LIBRARY_REFRESH_MOVIES",
          completedAt: "2026-12-25T08:07:00Z",
          summaryJson: { scanned: 10704, unmatched: 130, skipped: 10574 },
        },
        {
          jobKey: "HOUSEKEEPING",
          completedAt: "2026-12-25T09:59:30Z",
          summaryJson: { scanned: 1, unmatched: 1 },
        },
      ],
    }),
    ["MOVIE", "SERIES"],
  );
  assert.deepEqual(coverage, [
    {
      facet: "MOVIE",
      scan: {
        scanned: 10704,
        unmatched: 130,
        completedAt: "2026-12-25T08:07:00Z",
      },
    },
    { facet: "SERIES", scan: null },
  ]);
  assert.deepEqual(buildOpsCoverage(null, ["MOVIE"]), []);
});

// The newest run of a scan job is the one in flight, or the one that just
// failed; the counts belong to the last one that finished. Reading them from
// the newest run blanked the coverage for as long as a scan ran.
test("coverage keeps the last finished scan while a newer one runs or after it fails", () => {
  const coverage = buildOpsCoverage(
    system({
      latestJobRuns: [
        {
          jobKey: "LIBRARY_SCAN_MOVIES",
          status: "RUNNING",
          startedAt: "2026-12-25T09:58:00Z",
          completedAt: null,
        },
        {
          jobKey: "LIBRARY_SCAN_SERIES",
          status: "FAILED",
          startedAt: "2026-12-25T09:00:00Z",
          completedAt: "2026-12-25T09:01:00Z",
        },
        {
          jobKey: "LIBRARY_SCAN_ANIME",
          status: "CANCELLED",
          startedAt: "2026-12-25T09:30:00Z",
          completedAt: "2026-12-25T09:31:00Z",
        },
      ],
      completedScanRuns: [
        {
          jobKey: "LIBRARY_SCAN_MOVIES",
          completedAt: "2026-12-24T08:07:00Z",
          summaryJson: { scanned: 100, unmatched: 10 },
        },
        {
          jobKey: "LIBRARY_SCAN_SERIES",
          completedAt: "2026-12-23T08:07:00Z",
          summaryJson: { scanned: 40, unmatched: 0 },
        },
      ],
    }),
    ["MOVIE", "SERIES", "ANIME"],
  );
  assert.deepEqual(coverage, [
    {
      facet: "MOVIE",
      scan: {
        scanned: 100,
        unmatched: 10,
        completedAt: "2026-12-24T08:07:00Z",
      },
    },
    {
      facet: "SERIES",
      scan: { scanned: 40, unmatched: 0, completedAt: "2026-12-23T08:07:00Z" },
    },
    // Anime never finished a scan: the cancelled run offers no counts.
    { facet: "ANIME", scan: null },
  ]);
  assert.equal(opsIdentifiedPercent(coverage[0]!.scan!), 90);
});

test("coverage ignores a summary without both counts", () => {
  const coverage = buildOpsCoverage(
    system({
      completedScanRuns: [
        {
          jobKey: "LIBRARY_SCAN_ANIME",
          completedAt: "2026-12-25T08:07:00Z",
          summaryJson: { scanned: "283", unmatched: 9 },
        },
      ],
    }),
    ["ANIME"],
  );
  assert.deepEqual(coverage, [{ facet: "ANIME", scan: null }]);
});

test("the identified share never rounds a gap away", () => {
  assert.equal(opsIdentifiedPercent({ scanned: 10704, unmatched: 130 }), 98.7);
  assert.equal(opsIdentifiedPercent({ scanned: 100000, unmatched: 1 }), 99.9);
  assert.equal(opsIdentifiedPercent({ scanned: 283, unmatched: 0 }), 100);
  assert.equal(opsIdentifiedPercent({ scanned: 5, unmatched: 5 }), 0);
  assert.equal(opsIdentifiedPercent({ scanned: 0, unmatched: 0 }), null);
});

test("more unmatched than scanned is not a share of anything", () => {
  const counts = { scanned: 5, unmatched: 9 };
  assert.equal(opsScanCountsAreAPart(counts), false);
  assert.equal(opsIdentifiedPercent(counts), null);
  assert.equal(opsScanCountsAreAPart({ scanned: 5, unmatched: 5 }), true);
  assert.equal(opsScanCountsAreAPart({ scanned: 0, unmatched: 0 }), true);
});

// A member's own runs are listed by `activeJobRuns`. They were read in one
// request with fields that refuse anyone without system settings management,
// and the refusal took the runs away with it.
test("a viewer without system settings still gets the activity they may see", () => {
  assert.deepEqual(
    opsReads({ manageSystemSettings: false, manageCatalogSettings: false }),
    ["activity"],
  );
  assert.deepEqual(
    opsReads({ manageSystemSettings: true, manageCatalogSettings: false }),
    ["activity", "system"],
  );
  assert.deepEqual(
    opsReads({ manageSystemSettings: false, manageCatalogSettings: true }),
    ["activity", "catalog"],
  );

  const own = activity({
    activeJobRuns: [
      run({ id: "search", jobKey: "ACQUISITION_SEARCH", longRunning: true }),
      run({ id: "held", status: "PAUSED" }),
      run({ id: "next", status: "QUEUED" }),
    ],
    failedJobRuns: [
      {
        id: "f",
        jobKey: "TRANSCODE",
        displayName: "Transcode",
        completedAt: "2026-12-25T09:00:00Z",
      },
    ],
  });
  const running = buildOpsRunning(own, null, null, NOW);
  assert.deepEqual(
    running.runs.map((entry) => entry.id),
    ["search"],
  );
  assert.equal(running.queued, 1);
  // What the permission guards is unknown, not zero.
  assert.equal(running.services, null);
  assert.deepEqual(
    buildOpsQueue(input({ activity: own, system: null })).map((item) => [
      item.kind,
      item.count,
    ]),
    [
      ["jobsFailed", 1],
      ["jobsPaused", 1],
    ],
  );
  assert.deepEqual(buildOpsCoverage(null, ["MOVIE"]), []);
});

test("a source the page lists no comparison for stays in the list", () => {
  const catalog = opsCatalogFromPage({
    items: [
      {
        id: "a",
        name: "A",
        lastSyncAt: "2026-12-25T08:00:00Z",
        lastSyncOutcome: "FAILED",
      },
      {
        id: "b",
        name: "B",
        lastSyncAt: "2026-12-25T08:00:00Z",
        lastSyncOutcome: "ACTIVATED",
      },
    ],
    comparisons: [
      {
        sourceId: "b",
        comparison: {
          status: "COMPLETE",
          counts: { uncertain: 3, total: 20 },
        },
      },
      // A state for a source the page does not list is ignored.
      { sourceId: "z", comparison: { status: "FAILED", counts: null } },
    ],
  });
  assert.equal(catalog.capped, false);
  assert.deepEqual(
    catalog.sources.map((source) => [source.id, source.comparison]),
    [
      ["a", null],
      ["b", { status: "COMPLETE", counts: { uncertain: 3, total: 20 } }],
    ],
  );
  assert.deepEqual(
    buildOpsQueue(input({ catalog })).map((item) => [item.kind, item.count]),
    [
      ["sourcesFailing", 1],
      ["uncertainOffers", 3],
    ],
  );
  assert.deepEqual(opsCatalogFromPage(null), { sources: [], capped: false });
});

test("the header counts what the queue adds, by area, without double counting", () => {
  const queue = buildOpsQueue(
    input({
      attention: {
        pendingImports: { movie: 130, series: 0, anime: 33 },
        pendingRequests: 4,
        manualImports: 2,
      },
      system: system({ services: [{ key: "A", state: "FAILING" }] }),
      catalog: {
        capped: false,
        sources: [
          {
            id: "s",
            name: "S",
            lastSyncAt: null,
            lastSyncOutcome: "ACTIVATED",
            comparison: {
              status: "COMPLETE",
              counts: { uncertain: 7, total: 9 },
            },
          },
        ],
      },
    }),
  );
  // Requests and manual imports are already in the header's own count.
  assert.deepEqual(opsAttention(queue), {
    count: 1 + 130 + 33 + 7,
    areas: ["system", "imports", "catalogSources"],
  });
  assert.deepEqual(opsAttention([]), { count: 0, areas: [] });
});

test("a full page of exactly eight sources does not imply a ninth", () => {
  const items = Array.from({ length: OPS_CATALOG_SOURCES_LIMIT }, (_, i) => ({
    id: String(i),
    name: String(i),
    lastSyncAt: null,
    lastSyncOutcome: null,
  }));
  const page = { items, nextCursor: "7", comparisons: [] };
  assert.equal(opsCatalogFromPage(page).capped, false);
  const extra = opsCatalogFromPage({
    ...page,
    items: [...items, { ...items[0]!, id: "9" }],
  });
  assert.equal(extra.capped, true);
  assert.equal(extra.sources.length, OPS_CATALOG_SOURCES_LIMIT);
});
