import assert from "node:assert/strict";
import test from "node:test";

import {
  clearCatalogOfferDecisionMutation,
  decideCatalogOfferMutation,
} from "../graphql/catalog-comparison.ts";
import {
  CATALOG_MATCH_VERDICTS,
  type CatalogComparisonPage,
  type CatalogComparisonRow,
  type CatalogComparisonState,
  catalogComparisonView,
  catalogDecisionRequest,
  catalogEpisodeCode,
  catalogPageTitleIds,
  catalogRowFromEarlierRound,
  catalogRowsOfFacet,
  catalogTitleNameMap,
  catalogVerdictCount,
} from "./catalog-comparison.ts";

const completeState: CatalogComparisonState = {
  snapshotId: "snap-1",
  status: "COMPLETE",
  run: 3,
  completedAt: "2026-01-02T03:04:05Z",
  failureReason: null,
  counts: {
    owned: 7,
    missing: 2,
    versionDiffers: 1,
    notInCatalog: 4,
    uncertain: 3,
  },
};

function row(
  overrides: Partial<CatalogComparisonRow> = {},
): CatalogComparisonRow {
  return {
    offerId: "offer-1",
    kind: "MOVIE",
    title: "Harbor Lights",
    year: 2011,
    seasonNumber: null,
    episodeNumber: null,
    resolution: "1080p",
    videoCodec: null,
    targetTitleId: null,
    targetFacet: null,
    comparisonRun: 3,
    reasonCode: null,
    confidence: 95,
    candidates: [],
    appliedDecision: null,
    ...overrides,
  };
}

function page(
  overrides: Partial<CatalogComparisonPage<CatalogComparisonRow>> = {},
): CatalogComparisonPage<CatalogComparisonRow> {
  return {
    comparison: completeState,
    items: [],
    nextCursor: null,
    partial: false,
    warning: null,
    titles: new Map(),
    ...overrides,
  };
}

test("a comparison view shows loading only before its first page", () => {
  assert.equal(
    catalogComparisonView({ loading: true, error: null, page: null }),
    "loading",
  );
  assert.equal(
    catalogComparisonView({
      loading: true,
      error: null,
      page: page({ items: [row()] }),
    }),
    "rows",
    "a reload keeps the rows on screen",
  );
});

test("a failed read shows its error, also over rows it had", () => {
  assert.equal(
    catalogComparisonView({
      loading: false,
      error: "Could not load",
      page: page({ items: [row()] }),
    }),
    "error",
  );
});

test("a source without an active list has nothing to compare", () => {
  assert.equal(
    catalogComparisonView({
      loading: false,
      error: null,
      page: page({ comparison: null }),
    }),
    "noSnapshot",
  );
});

test("an empty plan of an unfinished comparison says why it is empty", () => {
  assert.equal(
    catalogComparisonView({
      loading: false,
      error: null,
      page: page({
        comparison: { ...completeState, status: "PENDING", counts: null },
        warning: "COMPARISON_INCOMPLETE",
      }),
    }),
    "incomplete",
  );
  assert.equal(
    catalogComparisonView({ loading: false, error: null, page: page() }),
    "empty",
  );
});

test("verdict counts come from the server, only while the comparison is complete", () => {
  assert.deepEqual(
    CATALOG_MATCH_VERDICTS.map((verdict) =>
      catalogVerdictCount(completeState.counts, verdict),
    ),
    [7, 2, 1, 4, 3],
  );
  assert.equal(catalogVerdictCount(null, "OWNED"), null);
});

test("a page names each local title once, targets and candidates alike", () => {
  const ids = catalogPageTitleIds([
    row({
      targetTitleId: "title-a",
      candidates: [
        {
          titleId: "title-a",
          reason: "CATALOG_SOURCE_EVIDENCE_IMDB",
          score: 100,
        },
        {
          titleId: "title-b",
          reason: "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR",
          score: 95,
        },
      ],
    }),
    row({ offerId: "offer-2", targetTitleId: null }),
    row({
      offerId: "offer-3",
      targetTitleId: "title-c",
      candidates: [
        {
          titleId: "title-b",
          reason: "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR",
          score: 80,
        },
      ],
    }),
  ]);
  assert.deepEqual(ids, ["title-a", "title-b", "title-c"]);
  assert.deepEqual(
    catalogPageTitleIds([{ targetTitleId: "title-d" }]),
    ["title-d"],
    "decisions name only their target",
  );
});

test("titles read for a page are found by id", () => {
  const names = catalogTitleNameMap([
    { id: "title-a", name: "Harbor Lights", year: 2011, facet: "MOVIE" },
  ]);
  assert.equal(names.get("title-a")?.name, "Harbor Lights");
  assert.equal(names.get("title-z"), undefined);
});

test("a row from an earlier round is told apart from the current round", () => {
  assert.equal(
    catalogRowFromEarlierRound(row({ comparisonRun: 2 }), completeState),
    true,
  );
  assert.equal(
    catalogRowFromEarlierRound(row({ comparisonRun: 3 }), completeState),
    false,
  );
  assert.equal(
    catalogRowFromEarlierRound(row({ comparisonRun: 1 }), null),
    false,
  );
});

test("the facet filter narrows the page shown and keeps every row without one", () => {
  const rows = [
    row({ offerId: "m", targetFacet: "MOVIE" }),
    row({ offerId: "s", targetFacet: "SERIES" }),
    row({ offerId: "n", targetFacet: null }),
  ];
  assert.deepEqual(
    catalogRowsOfFacet(rows, "SERIES").map((item) => item.offerId),
    ["s"],
  );
  assert.deepEqual(
    catalogRowsOfFacet(rows, null).map((item) => item.offerId),
    ["m", "s", "n"],
  );
});

test("an episode offer is coded by season and episode", () => {
  assert.equal(
    catalogEpisodeCode({ seasonNumber: 1, episodeNumber: 2 }),
    "S01E02",
  );
  assert.equal(
    catalogEpisodeCode({ seasonNumber: 12, episodeNumber: 104 }),
    "S12E104",
  );
  assert.equal(
    catalogEpisodeCode({ seasonNumber: 1, episodeNumber: null }),
    null,
  );
});

test("accepting a candidate decides the key with that title as the target", () => {
  assert.deepEqual(
    catalogDecisionRequest("source-1", "key-1", {
      kind: "accept",
      titleId: "title-b",
    }),
    {
      document: decideCatalogOfferMutation,
      variables: {
        sourceId: "source-1",
        offerKey: "key-1",
        decision: "ACCEPT",
        targetTitleId: "title-b",
      },
    },
  );
});

test("rejecting and ignoring decide the key with no target", () => {
  for (const [kind, decision] of [
    ["reject", "REJECT"],
    ["ignore", "IGNORE"],
  ] as const) {
    const request = catalogDecisionRequest("source-1", "key-1", { kind });
    assert.equal(request.document, decideCatalogOfferMutation, kind);
    assert.deepEqual(
      request.variables,
      { sourceId: "source-1", offerKey: "key-1", decision },
      kind,
    );
    assert.equal("targetTitleId" in request.variables, false, kind);
  }
});

test("undoing a decision clears it on the key", () => {
  assert.deepEqual(
    catalogDecisionRequest("source-1", "key-1", { kind: "clear" }),
    {
      document: clearCatalogOfferDecisionMutation,
      variables: { sourceId: "source-1", offerKey: "key-1" },
    },
  );
});
