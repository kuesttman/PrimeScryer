import {
  clearCatalogOfferDecisionMutation,
  decideCatalogOfferMutation,
} from "../graphql/catalog-comparison.ts";
import type { CatalogListLoad, CatalogPage } from "./catalog-sources.ts";

/**
 * The comparison of a catalog source's active list with the local catalog,
 * as Settings > Catalog sources shows it. Everything here is what the server
 * computed: the client lists it, never recomputes a verdict, a score or a
 * count.
 */

export type CatalogMatchVerdict =
  "OWNED" | "MISSING" | "VERSION_DIFFERS" | "NOT_IN_CATALOG" | "UNCERTAIN";

/** The verdicts the comparison lists, in the order the screen offers them. */
export const CATALOG_MATCH_VERDICTS: readonly CatalogMatchVerdict[] = [
  "OWNED",
  "MISSING",
  "VERSION_DIFFERS",
  "NOT_IN_CATALOG",
  "UNCERTAIN",
];

export type CatalogComparisonStatus =
  "PENDING" | "RUNNING" | "COMPLETE" | "FAILED";
export type CatalogOfferDecision = "ACCEPT" | "REJECT" | "IGNORE";
export type CatalogOfferKind = "MOVIE" | "EPISODE" | "UNKNOWN";
export type CatalogTitleFacet = "MOVIE" | "SERIES" | "ANIME";

export type CatalogVerdictCounts = {
  owned: number;
  missing: number;
  versionDiffers: number;
  notInCatalog: number;
  uncertain: number;
};

export type CatalogComparisonState = {
  snapshotId: string;
  status: CatalogComparisonStatus;
  run: number;
  completedAt: string | null;
  failureReason: string | null;
  /** Only while the comparison is complete. */
  counts: CatalogVerdictCounts | null;
};

export type CatalogMatchCandidate = {
  titleId: string;
  /** Evidence code (`CATALOG_SOURCE_EVIDENCE_*`). */
  reason: string;
  score: number;
};

/** An offer of the active list as a view selects it. */
export type CatalogComparisonOffer = {
  offerId: string;
  kind: CatalogOfferKind;
  title: string;
  year: number | null;
  seasonNumber: number | null;
  episodeNumber: number | null;
  resolution: string | null;
  videoCodec: string | null;
  targetTitleId: string | null;
  targetFacet: CatalogTitleFacet | null;
  comparisonRun: number;
};

/** A row of the comparison by verdict. */
export type CatalogComparisonRow = CatalogComparisonOffer & {
  reasonCode: string | null;
  confidence: number;
  candidates: CatalogMatchCandidate[];
  appliedDecision: CatalogOfferDecision | null;
};

/** A row of the review queue. */
export type CatalogReviewRow = CatalogComparisonOffer & {
  offerKey: string;
  reasonCode: string | null;
  confidence: number;
  candidates: CatalogMatchCandidate[];
};

/** A row of the dry-run plan. */
export type CatalogPlanRow = CatalogComparisonOffer & {
  verdict: CatalogMatchVerdict;
};

export type CatalogDecisionRecord = {
  offerKey: string;
  decision: CatalogOfferDecision;
  targetTitleId: string | null;
  offerTitle: string;
  decidedAt: string;
};

/** A local title a page names, read by id. */
export type CatalogTitleName = {
  id: string;
  name: string;
  year: number | null;
  facet: CatalogTitleFacet;
};

/**
 * A page of one comparison view, read with the state of the comparison in
 * the same statement, and the names of the local titles it names.
 */
export type CatalogComparisonPage<T> = CatalogPage<T> & {
  comparison: CatalogComparisonState | null;
  partial: boolean;
  warning: "COMPARISON_INCOMPLETE" | null;
  titles: ReadonlyMap<string, CatalogTitleName>;
};

export const CATALOG_COMPARISON_PAGE_SIZE = 50;
export const CATALOG_DECISION_PAGE_SIZE = 50;

/** The live events after which the comparison of a source reads differently. */
export const CATALOG_COMPARISON_EVENT_TYPES = [
  "CATALOG_SOURCE_SNAPSHOT_ACTIVATED",
  "CATALOG_SOURCE_COMPARISON_COMPLETED",
  "CATALOG_SOURCE_DECISION_CHANGED",
] as const;

export type CatalogComparisonView =
  "loading" | "error" | "noSnapshot" | "incomplete" | "empty" | "rows";

/**
 * Which of its states a comparison view shows. A reload keeps the page on
 * screen while it runs, so only the first read shows the loading state; a
 * failed read shows its error instead of rows that may be stale. A source
 * without an active list has nothing to compare, and the plan lists nothing
 * until the comparison completes.
 */
export function catalogComparisonView<T>(
  load: CatalogListLoad<T> & { page: CatalogComparisonPage<T> | null },
): CatalogComparisonView {
  if (load.error !== null) return "error";
  const page = load.page;
  if (page === null) return "loading";
  if (page.comparison === null) return "noSnapshot";
  if (page.items.length > 0) return "rows";
  return page.warning === "COMPARISON_INCOMPLETE" ? "incomplete" : "empty";
}

/** How many offers have `verdict`, while the comparison is complete. */
export function catalogVerdictCount(
  counts: CatalogVerdictCounts | null,
  verdict: CatalogMatchVerdict,
): number | null {
  if (counts === null) return null;
  switch (verdict) {
    case "OWNED":
      return counts.owned;
    case "MISSING":
      return counts.missing;
    case "VERSION_DIFFERS":
      return counts.versionDiffers;
    case "NOT_IN_CATALOG":
      return counts.notInCatalog;
    case "UNCERTAIN":
      return counts.uncertain;
  }
}

/**
 * The local titles a page names, each once, in the order the page names
 * them: every row's target and candidates, and every decision's target.
 */
export function catalogPageTitleIds(
  rows: ReadonlyArray<{
    targetTitleId: string | null;
    candidates?: ReadonlyArray<{ titleId: string }>;
  }>,
): string[] {
  const ids = new Set<string>();
  for (const row of rows) {
    if (row.targetTitleId !== null) ids.add(row.targetTitleId);
    for (const candidate of row.candidates ?? []) ids.add(candidate.titleId);
  }
  return [...ids];
}

/** The titles read for a page, by id. */
export function catalogTitleNameMap(
  titles: readonly CatalogTitleName[],
): ReadonlyMap<string, CatalogTitleName> {
  return new Map(titles.map((title) => [title.id, title]));
}

/**
 * Whether a row was written by an earlier round than the state's: its
 * verdict will be replaced once the current round completes.
 */
export function catalogRowFromEarlierRound(
  row: { comparisonRun: number },
  state: CatalogComparisonState | null,
): boolean {
  return state !== null && row.comparisonRun < state.run;
}

/**
 * The rows of a page whose target is in `facet`; every row when `facet` is
 * null. The server lists a verdict across facets, so this narrows the page
 * shown and never the pages read.
 */
export function catalogRowsOfFacet<T extends { targetFacet: string | null }>(
  rows: readonly T[],
  facet: string | null,
): T[] {
  if (facet === null) return [...rows];
  return rows.filter((row) => row.targetFacet === facet);
}

/** `S01E02` for an episode offer, or null. */
export function catalogEpisodeCode(offer: {
  seasonNumber: number | null;
  episodeNumber: number | null;
}): string | null {
  if (offer.seasonNumber === null || offer.episodeNumber === null) return null;
  const pad = (value: number) => String(value).padStart(2, "0");
  return `S${pad(offer.seasonNumber)}E${pad(offer.episodeNumber)}`;
}

/** What the operator does with an offer of the review queue or a decision. */
export type CatalogDecisionAction =
  | { kind: "accept"; titleId: string }
  | { kind: "reject" }
  | { kind: "ignore" }
  | { kind: "clear" };

export type CatalogDecisionRequest = {
  document: string;
  variables: Record<string, string>;
};

/**
 * The mutation an action sends. Accepting names the chosen candidate as the
 * target title and leaves the episode to the server, which reads it from
 * the offer; rejecting and ignoring name no target; clearing removes the
 * decision on the key.
 */
export function catalogDecisionRequest(
  sourceId: string,
  offerKey: string,
  action: CatalogDecisionAction,
): CatalogDecisionRequest {
  switch (action.kind) {
    case "accept":
      return {
        document: decideCatalogOfferMutation,
        variables: {
          sourceId,
          offerKey,
          decision: "ACCEPT",
          targetTitleId: action.titleId,
        },
      };
    case "reject":
      return {
        document: decideCatalogOfferMutation,
        variables: { sourceId, offerKey, decision: "REJECT" },
      };
    case "ignore":
      return {
        document: decideCatalogOfferMutation,
        variables: { sourceId, offerKey, decision: "IGNORE" },
      };
    case "clear":
      return {
        document: clearCatalogOfferDecisionMutation,
        variables: { sourceId, offerKey },
      };
  }
}
