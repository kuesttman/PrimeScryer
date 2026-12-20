import {
  clearCatalogOfferDecisionMutation,
  decideCatalogOfferMutation,
} from "../graphql/catalog-comparison.ts";
import type { DomainEvent } from "../reactive/domain-event-feed.ts";
import type {
  CatalogCursorRead,
  CatalogCursorWatch,
} from "./catalog-cursor-list.ts";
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
  status: CatalogComparisonStatus;
  run: number;
  completedAt: string | null;
  failureReason: string | null;
  /**
   * Only the comparison by verdict asks for them, and only a complete
   * comparison has them.
   */
  counts?: CatalogVerdictCounts | null;
};

export type CatalogMatchCandidate = {
  titleId: string;
  /** Evidence code (`CATALOG_SOURCE_EVIDENCE_*`). */
  reason: string;
  score: number;
};

/** An offer of the active list as every row names it. */
export type CatalogComparisonOffer = {
  offerId: string;
  kind: CatalogOfferKind;
  title: string;
  year: number | null;
  seasonNumber: number | null;
  episodeNumber: number | null;
  resolution: string | null;
  videoCodec: string | null;
};

/** A row of the comparison by verdict. */
export type CatalogComparisonRow = CatalogComparisonOffer & {
  targetTitleId: string | null;
  targetFacet: CatalogTitleFacet | null;
  comparisonRun: number;
  reasonCode: string | null;
  confidence: number;
  candidates: CatalogMatchCandidate[];
  appliedDecision: CatalogOfferDecision | null;
};

/** A row of the review queue: it names candidates, not a target. */
export type CatalogReviewRow = CatalogComparisonOffer & {
  offerKey: string;
  comparisonRun: number;
  reasonCode: string | null;
  confidence: number;
  candidates: CatalogMatchCandidate[];
};

/** A row of the dry-run plan. */
export type CatalogPlanRow = CatalogComparisonOffer & {
  targetTitleId: string | null;
  targetFacet: CatalogTitleFacet | null;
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
  /** Only the plan asks for it, the one view the server sends it on. */
  warning?: "COMPARISON_INCOMPLETE" | null;
  titles: ReadonlyMap<string, CatalogTitleName>;
};

export const CATALOG_COMPARISON_PAGE_SIZE = 50;
export const CATALOG_DECISION_PAGE_SIZE = 50;

/**
 * The live events after which the comparison of a source reads differently.
 * A change of the source itself counts: archiving it withdraws its active
 * list.
 */
export const CATALOG_COMPARISON_EVENT_TYPES = [
  "CATALOG_SOURCE_CHANGED",
  "CATALOG_SOURCE_SNAPSHOT_ACTIVATED",
  "CATALOG_SOURCE_COMPARISON_COMPLETED",
  "CATALOG_SOURCE_DECISION_CHANGED",
] as const;

const COMPARISON_EVENTS: ReadonlySet<string> = new Set(
  CATALOG_COMPARISON_EVENT_TYPES,
);

/** The source a catalog source event is about, if it names one. */
export function catalogEventSourceId(event: DomainEvent): string | null {
  const payload = event.payloadJson as
    { data?: { source_id?: unknown } } | null | undefined;
  const sourceId = payload?.data?.source_id;
  return typeof sourceId === "string" ? sourceId : null;
}

/** Whether a live event changes what the comparison of `sourceId` reads. */
export function catalogComparisonEventFor(
  event: DomainEvent,
  sourceId: string,
): boolean {
  return (
    event.eventType !== null &&
    COMPARISON_EVENTS.has(event.eventType) &&
    catalogEventSourceId(event) === sourceId
  );
}

/**
 * While a page shows a comparison round pending or running, the list reads
 * it again after each of these delays. A round that fails publishes no
 * event, so without these reads the screen would show it running forever;
 * a round that completes is also read from its event. About twelve minutes
 * in all, then only events and the operator read the list.
 */
export const CATALOG_COMPARISON_WATCH: CatalogCursorWatch<{
  comparison: { status: CatalogComparisonStatus } | null;
}> = {
  active: (page) =>
    page.comparison?.status === "PENDING" ||
    page.comparison?.status === "RUNNING",
  delaysMs: [
    5_000, 10_000, 20_000, 30_000, 60_000, 60_000, 120_000, 120_000, 300_000,
  ],
};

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
    targetTitleId?: string | null;
    candidates?: ReadonlyArray<{ titleId: string }>;
  }>,
): string[] {
  const ids = new Set<string>();
  for (const row of rows) {
    if (row.targetTitleId) ids.add(row.targetTitleId);
    for (const candidate of row.candidates ?? []) ids.add(candidate.titleId);
  }
  return [...ids];
}

/**
 * Reads a page of a comparison view, then the names of the local titles
 * `titleIds` picks from its rows. The names are a second request, so before
 * it starts the read checks it still counts: a list that was stopped, moved
 * on, or hidden since the page was asked for does not send it, and reads the
 * page again when it is shown.
 */
export async function readCatalogPageWithNames<
  TItem,
  TRaw extends CatalogPage<TItem>,
>({
  readPage,
  readNames,
  titleIds,
  isCurrent,
}: {
  readPage: () => Promise<CatalogCursorRead<TRaw>>;
  readNames: (ids: string[]) => Promise<ReadonlyMap<string, CatalogTitleName>>;
  titleIds: (items: TItem[]) => string[];
  isCurrent: () => boolean;
}): Promise<
  CatalogCursorRead<TRaw & { titles: ReadonlyMap<string, CatalogTitleName> }>
> {
  const { page, error } = await readPage();
  if (error || !page) return { page: null, error };
  if (!isCurrent()) return { page: null, error: null, superseded: true };
  const titles = await readNames(titleIds(page.items));
  return { page: { ...page, titles }, error: null };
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
 * The candidates of a review row the viewer may accept, and how many others
 * there are. Accepting picks a destination, which is a choice, so it is
 * offered only for a title whose facet is known and visible. A title in a
 * facet the viewer hid, or one the instance turned off, is only counted; so
 * is a title the names read did not bring back, as when the viewer may not
 * see its library or the read failed, since its facet is unknown.
 */
export function catalogAcceptableCandidates<T extends { titleId: string }>(
  candidates: readonly T[],
  titles: ReadonlyMap<string, { facet: string }>,
  isVisible: (facet: string | null | undefined) => boolean,
): { offered: T[]; withheldCount: number } {
  const offered = candidates.filter((candidate) => {
    const facet = titles.get(candidate.titleId)?.facet;
    return facet !== undefined && isVisible(facet);
  });
  return { offered, withheldCount: candidates.length - offered.length };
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
