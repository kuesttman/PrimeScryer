import { Check, EyeOff, Undo2, X } from "lucide-react";
import * as React from "react";
import { type Client, useClient } from "urql";

import {
  CatalogCandidateList,
  CatalogComparisonPager,
  CatalogComparisonStateSummary,
  CatalogComparisonViewMessage,
  CatalogLocalTitle,
  CatalogOfferCell,
  DECISION_KEY,
  MUTED_TEXT_CLASS,
  VERDICT_KEY,
  VERDICT_TONE,
} from "@/components/views/settings/catalog-sources/catalog-comparison-parts";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Table,
  TableActionsCell,
  TableActionsHead,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useReactiveRefresh } from "@/lib/context/reactive-refresh-context";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { useFacets } from "@/lib/facets/use-facets";
import {
  catalogAcquisitionPlanQuery,
  catalogComparisonPageQuery,
  catalogComparisonTitlesQuery,
  catalogOfferDecisionsQuery,
  catalogReviewQueueQuery,
  recomputeCatalogComparisonMutation,
} from "@/lib/graphql/catalog-comparison";
import {
  type CatalogCursorRead,
  useCatalogCursorList,
} from "@/lib/hooks/use-catalog-cursor-list";
import {
  CATALOG_COMPARISON_PAGE_SIZE,
  CATALOG_COMPARISON_WATCH,
  CATALOG_DECISION_PAGE_SIZE,
  CATALOG_MATCH_VERDICTS,
  type CatalogComparisonPage,
  type CatalogComparisonRow,
  type CatalogComparisonView,
  type CatalogDecisionAction,
  type CatalogDecisionRecord,
  type CatalogMatchVerdict,
  type CatalogPlanRow,
  type CatalogReviewRow,
  type CatalogTitleName,
  catalogComparisonEventFor,
  catalogComparisonView,
  catalogDecisionRequest,
  catalogPageTitleIds,
  catalogRowFromEarlierRound,
  catalogRowsOfFacet,
  catalogTitleNameMap,
  catalogVerdictCount,
} from "@/lib/utils/catalog-comparison";
import {
  type CatalogDecisionLock,
  createCatalogDecisionLock,
} from "@/lib/utils/catalog-decision-lock";
import {
  catalogCompareReasonText,
  catalogSourceErrorMessage,
} from "@/lib/utils/catalog-source-error-message";
import {
  type CatalogPage,
  type CatalogSource,
  catalogListView,
} from "@/lib/utils/catalog-sources";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { selectorId } from "@/lib/utils/dom-ids";

type ComparisonTab = "comparison" | "review" | "decisions" | "plan";

/** A comparison page as the server sends it, before its titles are read. */
type RawComparisonPage<T> = Omit<CatalogComparisonPage<T>, "titles">;

const HEAD_CLASS = `font-semibold ${MUTED_TEXT_CLASS}`;
const HEADER_ROW_CLASS =
  "border-[var(--scry-border3)] bg-[var(--scry-inset)] hover:bg-[var(--scry-inset)]";
const ROW_CLASS = "border-[var(--scry-border3)] align-top";

/** The local titles a page names, read by id in one query. */
async function readTitleNames(
  client: Client,
  ids: readonly string[],
): Promise<ReadonlyMap<string, CatalogTitleName>> {
  if (ids.length === 0) return new Map();
  const result = await client
    .query<{ titles?: { items: CatalogTitleName[] } | null }>(
      catalogComparisonTitlesQuery,
      { ids, limit: ids.length },
    )
    .toPromise();
  // A title that cannot be read is shown by its id.
  return catalogTitleNameMap(result.data?.titles?.items ?? []);
}

/**
 * Reads one page of a list of the comparison and then the names of the
 * local titles `titleIds` picks from its rows, so a page costs two queries
 * whatever its size.
 */
async function readPageWithTitles<TItem, TRaw extends CatalogPage<TItem>>(
  client: Client,
  document: string,
  field: string,
  variables: Record<string, unknown>,
  titleIds: (items: TItem[]) => string[],
): Promise<
  CatalogCursorRead<TRaw & { titles: ReadonlyMap<string, CatalogTitleName> }>
> {
  const result = await client
    .query<Record<string, TRaw | null | undefined>>(document, variables, {
      requestPolicy: "network-only",
    })
    .toPromise();
  const page = result.data?.[field];
  if (result.error || !page) return { page: null, error: result.error };
  const titles = await readTitleNames(client, titleIds(page.items));
  return { page: { ...page, titles }, error: null };
}

/**
 * Asks the list shown for one more read after a live event about the
 * source's comparison: a change of the source, a new list, a completed round
 * or a decision.
 */
function useComparisonEvents(
  aliasKey: string,
  sourceId: string,
  request: () => void,
) {
  const { registerReactiveRefresh } = useReactiveRefresh();
  const requestRef = React.useRef(request);
  React.useEffect(() => {
    requestRef.current = request;
  }, [request]);
  React.useEffect(
    () =>
      registerReactiveRefresh({
        aliasKey,
        predicate: (event) => catalogComparisonEventFor(event, sourceId),
        run: () => requestRef.current(),
      }),
    [aliasKey, registerReactiveRefresh, sourceId],
  );
}

/**
 * Queues a new comparison round of the source; `onQueued` reads the list
 * shown again, whose state then says the round is pending.
 */
function useRecompute(source: CatalogSource, onQueued: () => void) {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();
  const [recomputing, setRecomputing] = React.useState(false);
  const recompute = React.useCallback(async () => {
    setRecomputing(true);
    try {
      const result = await client
        .mutation<{ recomputeCatalogComparison?: string | null }>(
          recomputeCatalogComparisonMutation,
          { sourceId: source.id },
        )
        .toPromise();
      const answer = result.data?.recomputeCatalogComparison;
      if (result.error || !answer) {
        showStatus(
          catalogSourceErrorMessage(
            result.error,
            t,
            t("catalogComparison.recomputeError"),
          ),
          { level: "ERROR" },
        );
        return;
      }
      showStatus(
        answer === "REQUESTED"
          ? t("catalogComparison.recomputeRequested", { name: source.name })
          : t("catalogComparison.recomputeNoSnapshot", { name: source.name }),
      );
      onQueued();
    } catch {
      showStatus(t("catalogComparison.recomputeError"), { level: "ERROR" });
    } finally {
      setRecomputing(false);
    }
  }, [client, onQueued, showStatus, source.id, source.name, t]);
  return { recomputing, recompute };
}

/** Whether a view shows its pager: with rows, or on an empty later page. */
function pagerShown(
  view: CatalogComparisonView | "rows",
  pageNumber: number,
  nextCursor: string | null,
): boolean {
  if (view !== "rows" && view !== "empty") return false;
  return pageNumber > 1 || nextCursor !== null;
}

type PanelProps = { source: CatalogSource };

type DecidingPanelProps = PanelProps & {
  /** The keys with a decision in flight, shared by every tab of the dialog. */
  lock: CatalogDecisionLock;
};

/** The offers of one verdict, with the evidence of each match. */
function ComparisonPanel({ source }: PanelProps) {
  const client = useClient();
  const t = useTranslate();
  const facets = useFacets();
  const [verdict, setVerdict] = React.useState<CatalogMatchVerdict>("OWNED");
  const [facetFilter, setFacetFilter] = React.useState<string | null>(null);
  const read = React.useCallback(
    (cursor: string | null) =>
      readPageWithTitles<
        CatalogComparisonRow,
        RawComparisonPage<CatalogComparisonRow>
      >(
        client,
        catalogComparisonPageQuery,
        "catalogComparisonPage",
        {
          sourceId: source.id,
          verdict,
          limit: CATALOG_COMPARISON_PAGE_SIZE,
          cursor,
        },
        catalogPageTitleIds,
      ),
    [client, source.id, verdict],
  );
  const list = useCatalogCursorList<
    CatalogComparisonRow,
    CatalogComparisonPage<CatalogComparisonRow>
  >({
    listKey: `${source.id}:${verdict}`,
    read,
    errorKey: "catalogComparison.loadError",
    watch: CATALOG_COMPARISON_WATCH,
  });
  useComparisonEvents(
    "settings:catalog-comparison:rows",
    source.id,
    list.request,
  );
  const { recomputing, recompute } = useRecompute(source, list.request);

  const view = catalogComparisonView(list.load);
  const page = list.load.page;
  const state = page?.comparison ?? null;
  // A facet hidden since it was chosen no longer narrows the page.
  const shownFacet =
    facetFilter !== null && facets.isVisible(facetFilter) ? facetFilter : null;
  const rows = catalogRowsOfFacet(page?.items ?? [], shownFacet);

  return (
    <div className="space-y-3">
      {state ? (
        <CatalogComparisonStateSummary
          state={state}
          partial={page?.partial ?? false}
          recomputing={recomputing}
          onRecompute={() => void recompute()}
        />
      ) : null}
      <div className="space-y-2">
        <div
          role="group"
          aria-label={t("catalogComparison.filterVerdict")}
          className="flex flex-wrap items-center gap-2"
        >
          <span className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
            {t("catalogComparison.filterVerdict")}
          </span>
          {CATALOG_MATCH_VERDICTS.map((option) => {
            const count = catalogVerdictCount(state?.counts ?? null, option);
            return (
              <Button
                key={option}
                id={selectorId("settings-catalog-comparison-verdict", option)}
                type="button"
                size="sm"
                variant={option === verdict ? "primary" : "secondary"}
                aria-pressed={option === verdict}
                onClick={() => setVerdict(option)}
              >
                {t(VERDICT_KEY[option])}
                {count === null ? null : (
                  <span className="tabular-nums opacity-80">{count}</span>
                )}
              </Button>
            );
          })}
        </div>
        <div
          role="group"
          aria-label={t("catalogComparison.filterFacet")}
          className="flex flex-wrap items-center gap-2"
        >
          <span className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
            {t("catalogComparison.filterFacet")}
          </span>
          <Button
            id="settings-catalog-comparison-facet-all"
            type="button"
            size="sm"
            variant={shownFacet === null ? "primary" : "secondary"}
            aria-pressed={shownFacet === null}
            onClick={() => setFacetFilter(null)}
          >
            {t("label.all")}
          </Button>
          {facets.facets.map((facet) => (
            <Button
              key={facet.id}
              id={selectorId("settings-catalog-comparison-facet", facet.id)}
              type="button"
              size="sm"
              variant={shownFacet === facet.id ? "primary" : "secondary"}
              aria-pressed={shownFacet === facet.id}
              onClick={() => setFacetFilter(facet.id)}
            >
              {t(facet.navLabelKey)}
            </Button>
          ))}
        </div>
      </div>

      {view !== "rows" ? (
        <CatalogComparisonViewMessage
          view={view}
          error={list.load.error}
          pageNumber={list.pageNumber}
          emptyKey="catalogComparison.verdictEmpty"
          idPrefix="settings-catalog-comparison"
          onRetry={list.restart}
        />
      ) : rows.length === 0 ? (
        <p className={`text-sm ${MUTED_TEXT_CLASS}`}>
          {t("catalogComparison.facetFilteredEmpty")}
        </p>
      ) : (
        <Table overflow="clip" layout="fixed" density="dense">
          <TableHeader>
            <TableRow className={HEADER_ROW_CLASS}>
              <TableHead className={`w-[28%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnOffer")}
              </TableHead>
              <TableHead className={`w-[24%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnLocalTitle")}
              </TableHead>
              <TableHead className={`w-[18%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnResult")}
              </TableHead>
              <TableHead className={HEAD_CLASS}>
                {t("catalogComparison.columnEvidence")}
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((row) => (
              <TableRow
                key={row.offerId}
                id={selectorId("settings-catalog-comparison-row", row.offerId)}
                className={ROW_CLASS}
              >
                <TableCell>
                  <CatalogOfferCell offer={row} />
                </TableCell>
                <TableCell>
                  <CatalogLocalTitle
                    titleId={row.targetTitleId}
                    titles={page?.titles ?? new Map()}
                    facet={row.targetFacet}
                  />
                </TableCell>
                <TableCell className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
                  <Badge tone={VERDICT_TONE[verdict]}>
                    {t(VERDICT_KEY[verdict])}
                  </Badge>
                  {row.reasonCode ? (
                    <div>{catalogCompareReasonText(row.reasonCode, t)}</div>
                  ) : null}
                  <div className="tabular-nums">
                    {t("catalogComparison.confidence", {
                      value: row.confidence,
                    })}
                  </div>
                  {row.appliedDecision ? (
                    <Badge tone="accent">
                      {t(DECISION_KEY[row.appliedDecision])}
                    </Badge>
                  ) : null}
                  {catalogRowFromEarlierRound(row, state) ? (
                    <div>{t("catalogComparison.staleRow")}</div>
                  ) : null}
                </TableCell>
                <TableCell>
                  <CatalogCandidateList
                    candidates={row.candidates}
                    titles={page?.titles ?? new Map()}
                  />
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}

      {pagerShown(view, list.pageNumber, page?.nextCursor ?? null) ? (
        <CatalogComparisonPager
          idPrefix="settings-catalog-comparison"
          pageNumber={list.pageNumber}
          hasNext={Boolean(page?.nextCursor)}
          loading={list.load.loading}
          onPrevious={list.goPrevious}
          onNext={list.goNext}
        />
      ) : null}
    </div>
  );
}

/**
 * Runs a decision of the operator and reads the list again once it went
 * through; live events that arrive meanwhile wait for it. A key with a
 * decision in flight takes no other until that one answers, on any tab of
 * the dialog: `isPending` says which keys to offer no action on.
 */
function useDecide(
  source: CatalogSource,
  lock: CatalogDecisionLock,
  hold: () => (options?: { read?: boolean }) => void,
) {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();
  const pending = React.useSyncExternalStore(
    lock.subscribe,
    lock.pending,
    lock.pending,
  );
  const lockKey = React.useCallback(
    (offerKey: string) => `${source.id}\u0000${offerKey}`,
    [source.id],
  );
  const isPending = React.useCallback(
    (offerKey: string) => pending.has(lockKey(offerKey)),
    [lockKey, pending],
  );
  const decide = React.useCallback(
    async (offerKey: string, title: string, action: CatalogDecisionAction) => {
      const request = catalogDecisionRequest(source.id, offerKey, action);
      const failure =
        action.kind === "clear"
          ? t("catalogComparison.clearError")
          : t("catalogComparison.decisionError");
      await lock.run(lockKey(offerKey), async () => {
        const release = hold();
        let changed = false;
        try {
          const result = await client
            .mutation<{
              decideCatalogOffer?: { offerKey: string } | null;
              clearCatalogOfferDecision?: string | null;
            }>(request.document, request.variables)
            .toPromise();
          const answered =
            action.kind === "clear"
              ? result.data?.clearCatalogOfferDecision
              : result.data?.decideCatalogOffer;
          if (result.error || !answered) {
            showStatus(catalogSourceErrorMessage(result.error, t, failure), {
              level: "ERROR",
            });
            return;
          }
          changed = true;
          if (action.kind !== "clear") {
            showStatus(t("catalogComparison.decided", { title }), {
              level: "SUCCESS",
            });
          } else if (answered === "CLEARED") {
            showStatus(t("catalogComparison.cleared", { title }), {
              level: "SUCCESS",
            });
          } else {
            showStatus(t("catalogComparison.nothingToClear", { title }));
          }
        } catch {
          showStatus(failure, { level: "ERROR" });
        } finally {
          release({ read: changed });
        }
      });
    },
    [client, hold, lock, lockKey, showStatus, source.id, t],
  );
  return { isPending, decide };
}

/** Offers the comparison could not settle, with the decisions they take. */
function ReviewPanel({ source, lock }: DecidingPanelProps) {
  const client = useClient();
  const t = useTranslate();
  const read = React.useCallback(
    (cursor: string | null) =>
      readPageWithTitles<CatalogReviewRow, RawComparisonPage<CatalogReviewRow>>(
        client,
        catalogReviewQueueQuery,
        "catalogReviewQueue",
        { sourceId: source.id, limit: CATALOG_COMPARISON_PAGE_SIZE, cursor },
        catalogPageTitleIds,
      ),
    [client, source.id],
  );
  const list = useCatalogCursorList<
    CatalogReviewRow,
    CatalogComparisonPage<CatalogReviewRow>
  >({
    listKey: source.id,
    read,
    errorKey: "catalogComparison.loadError",
    watch: CATALOG_COMPARISON_WATCH,
  });
  useComparisonEvents(
    "settings:catalog-comparison:review",
    source.id,
    list.request,
  );
  const { recomputing, recompute } = useRecompute(source, list.request);
  const { isPending, decide } = useDecide(source, lock, list.hold);

  const view = catalogComparisonView(list.load);
  const page = list.load.page;
  const state = page?.comparison ?? null;
  const titles = page?.titles ?? new Map<string, CatalogTitleName>();

  return (
    <div className="space-y-3">
      <p className={`text-sm ${MUTED_TEXT_CLASS}`}>
        {t("catalogComparison.reviewHelp")}
      </p>
      {state ? (
        <CatalogComparisonStateSummary
          state={state}
          partial={page?.partial ?? false}
          recomputing={recomputing}
          onRecompute={() => void recompute()}
        />
      ) : null}
      {view !== "rows" ? (
        <CatalogComparisonViewMessage
          view={view}
          error={list.load.error}
          pageNumber={list.pageNumber}
          emptyKey="catalogComparison.reviewEmpty"
          idPrefix="settings-catalog-review"
          onRetry={list.restart}
        />
      ) : (
        <Table overflow="clip" layout="fixed" density="dense">
          <TableHeader>
            <TableRow className={HEADER_ROW_CLASS}>
              <TableHead className={`w-[26%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnOffer")}
              </TableHead>
              <TableHead className={`w-[20%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnResult")}
              </TableHead>
              <TableHead className={HEAD_CLASS}>
                {t("catalogComparison.columnEvidence")}
              </TableHead>
              <TableActionsHead className="w-32">
                {t("label.actions")}
              </TableActionsHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {(page?.items ?? []).map((row) => {
              const busy = isPending(row.offerKey);
              return (
                <TableRow
                  key={row.offerId}
                  id={selectorId("settings-catalog-review-row", row.offerId)}
                  className={ROW_CLASS}
                >
                  <TableCell>
                    <CatalogOfferCell offer={row} />
                  </TableCell>
                  <TableCell className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
                    <Badge tone={VERDICT_TONE.UNCERTAIN}>
                      {t(VERDICT_KEY.UNCERTAIN)}
                    </Badge>
                    {row.reasonCode ? (
                      <div>{catalogCompareReasonText(row.reasonCode, t)}</div>
                    ) : null}
                    <div className="tabular-nums">
                      {t("catalogComparison.confidence", {
                        value: row.confidence,
                      })}
                    </div>
                    {catalogRowFromEarlierRound(row, state) ? (
                      <div>{t("catalogComparison.staleRow")}</div>
                    ) : null}
                  </TableCell>
                  <TableCell>
                    <CatalogCandidateList
                      candidates={row.candidates}
                      titles={titles}
                      renderAction={(candidate) => (
                        <Button
                          id={selectorId(
                            "settings-catalog-review-accept",
                            row.offerId,
                            candidate.titleId,
                          )}
                          type="button"
                          size="sm"
                          variant="secondary"
                          disabled={busy}
                          onClick={() =>
                            void decide(row.offerKey, row.title, {
                              kind: "accept",
                              titleId: candidate.titleId,
                            })
                          }
                        >
                          <Check className="h-4 w-4" />
                          {t("catalogComparison.accept")}
                        </Button>
                      )}
                    />
                  </TableCell>
                  <TableActionsCell className="w-32">
                    <div className="flex flex-col items-stretch gap-1">
                      <Button
                        id={selectorId(
                          "settings-catalog-review-reject",
                          row.offerId,
                        )}
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={busy}
                        onClick={() =>
                          void decide(row.offerKey, row.title, {
                            kind: "reject",
                          })
                        }
                      >
                        <X className="h-4 w-4" />
                        {t("catalogComparison.reject")}
                      </Button>
                      <Button
                        id={selectorId(
                          "settings-catalog-review-ignore",
                          row.offerId,
                        )}
                        type="button"
                        size="sm"
                        variant="outline"
                        disabled={busy}
                        onClick={() =>
                          void decide(row.offerKey, row.title, {
                            kind: "ignore",
                          })
                        }
                      >
                        <EyeOff className="h-4 w-4" />
                        {t("catalogComparison.ignore")}
                      </Button>
                    </div>
                  </TableActionsCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
      {pagerShown(view, list.pageNumber, page?.nextCursor ?? null) ? (
        <CatalogComparisonPager
          idPrefix="settings-catalog-review"
          pageNumber={list.pageNumber}
          hasNext={Boolean(page?.nextCursor)}
          loading={list.load.loading}
          onPrevious={list.goPrevious}
          onNext={list.goNext}
        />
      ) : null}
    </div>
  );
}

type DecisionPage = CatalogPage<CatalogDecisionRecord> & {
  titles: ReadonlyMap<string, CatalogTitleName>;
};

/** The decisions on the source's offers, newest first, each undoable. */
function DecisionsPanel({ source, lock }: DecidingPanelProps) {
  const client = useClient();
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const read = React.useCallback(
    (cursor: string | null) =>
      readPageWithTitles<
        CatalogDecisionRecord,
        CatalogPage<CatalogDecisionRecord>
      >(
        client,
        catalogOfferDecisionsQuery,
        "catalogOfferDecisions",
        {
          sourceId: source.id,
          limit: CATALOG_DECISION_PAGE_SIZE,
          cursor,
        },
        catalogPageTitleIds,
      ),
    [client, source.id],
  );
  const list = useCatalogCursorList<CatalogDecisionRecord, DecisionPage>({
    listKey: source.id,
    read,
    errorKey: "catalogComparison.decisionsLoadError",
  });
  useComparisonEvents(
    "settings:catalog-comparison:decisions",
    source.id,
    list.request,
  );
  const { isPending, decide } = useDecide(source, lock, list.hold);

  const view = catalogListView(list.load);
  const page = list.load.page;

  return (
    <div className="space-y-3">
      <p className={`text-sm ${MUTED_TEXT_CLASS}`}>
        {t("catalogComparison.decisionsHelp")}
      </p>
      {view !== "rows" ? (
        <CatalogComparisonViewMessage
          view={view}
          error={list.load.error}
          pageNumber={list.pageNumber}
          emptyKey="catalogComparison.decisionsEmpty"
          idPrefix="settings-catalog-decisions"
          onRetry={list.restart}
        />
      ) : (
        <Table overflow="clip" layout="fixed" density="dense">
          <TableHeader>
            <TableRow className={HEADER_ROW_CLASS}>
              <TableHead className={`w-[32%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnOffer")}
              </TableHead>
              <TableHead className={HEAD_CLASS}>
                {t("catalogComparison.columnDecision")}
              </TableHead>
              <TableHead className={`w-[22%] ${HEAD_CLASS}`}>
                {t("catalogComparison.columnDecidedAt")}
              </TableHead>
              <TableActionsHead className="w-28">
                {t("label.actions")}
              </TableActionsHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {(page?.items ?? []).map((record) => (
              <TableRow
                key={record.offerKey}
                id={selectorId(
                  "settings-catalog-decision-row",
                  record.offerKey,
                )}
                className={ROW_CLASS}
              >
                <TableCell className="break-words font-medium text-[var(--scry-ink)]">
                  {record.offerTitle}
                </TableCell>
                <TableCell className="space-y-1">
                  <Badge tone="accent">
                    {t(DECISION_KEY[record.decision])}
                  </Badge>
                  {record.decision === "ACCEPT" ? (
                    <CatalogLocalTitle
                      titleId={record.targetTitleId}
                      titles={page?.titles ?? new Map()}
                    />
                  ) : null}
                </TableCell>
                <TableCell className={MUTED_TEXT_CLASS}>
                  {formatUiDateTime(record.decidedAt, dateTimeFormat, {
                    fallback: record.decidedAt,
                  })}
                </TableCell>
                <TableActionsCell className="w-28">
                  <Button
                    id={selectorId(
                      "settings-catalog-decision-undo",
                      record.offerKey,
                    )}
                    type="button"
                    size="sm"
                    variant="outline"
                    disabled={isPending(record.offerKey)}
                    onClick={() =>
                      void decide(record.offerKey, record.offerTitle, {
                        kind: "clear",
                      })
                    }
                  >
                    <Undo2 className="h-4 w-4" />
                    {t("catalogComparison.undo")}
                  </Button>
                </TableActionsCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
      {pagerShown(view, list.pageNumber, page?.nextCursor ?? null) ? (
        <CatalogComparisonPager
          idPrefix="settings-catalog-decisions"
          pageNumber={list.pageNumber}
          hasNext={Boolean(page?.nextCursor)}
          loading={list.load.loading}
          onPrevious={list.goPrevious}
          onNext={list.goNext}
        />
      ) : null}
    </div>
  );
}

/**
 * The dry-run acquisition plan: what the comparison would acquire. It is a
 * simulation; nothing on this panel searches or downloads.
 */
function PlanPanel({ source }: PanelProps) {
  const client = useClient();
  const t = useTranslate();
  const facets = useFacets();
  const { filter: visibleOnly } = facets;
  const read = React.useCallback(
    (cursor: string | null) =>
      readPageWithTitles<CatalogPlanRow, RawComparisonPage<CatalogPlanRow>>(
        client,
        catalogAcquisitionPlanQuery,
        "catalogAcquisitionPlan",
        { sourceId: source.id, limit: CATALOG_COMPARISON_PAGE_SIZE, cursor },
        // Only the rows shown name a title worth reading.
        (items) =>
          catalogPageTitleIds(visibleOnly(items, (row) => row.targetFacet)),
      ),
    [client, source.id, visibleOnly],
  );
  const list = useCatalogCursorList<
    CatalogPlanRow,
    CatalogComparisonPage<CatalogPlanRow>
  >({
    // Facets shown again need their names read, so a change of the hidden
    // facets reads the plan from its start.
    listKey: `${source.id}:${facets.ids.join(",")}`,
    read,
    errorKey: "catalogComparison.planLoadError",
    watch: CATALOG_COMPARISON_WATCH,
  });
  useComparisonEvents(
    "settings:catalog-comparison:plan",
    source.id,
    list.request,
  );
  const { recomputing, recompute } = useRecompute(source, list.request);

  const view = catalogComparisonView(list.load);
  const page = list.load.page;
  const state = page?.comparison ?? null;
  // The plan is a choice: facets the viewer hid are left out of it, as the
  // server leaves out the ones turned off for the instance.
  const items = page?.items ?? [];
  const rows = facets.filter(items, (row) => row.targetFacet);
  const hiddenCount = items.length - rows.length;

  return (
    <div className="space-y-3">
      <div
        role="note"
        id="settings-catalog-plan-dry-run"
        className="rounded-[10px] border border-[var(--scry-info-border)] bg-[var(--scry-info-bg)] p-3 text-sm text-[var(--scry-info-text)]"
      >
        <div className="font-semibold">{t("catalogComparison.planDryRun")}</div>
        <div>{t("catalogComparison.planHelp")}</div>
      </div>
      {state ? (
        <CatalogComparisonStateSummary
          state={state}
          partial={page?.partial ?? false}
          recomputing={recomputing}
          onRecompute={() => void recompute()}
        />
      ) : null}
      {view !== "rows" ? (
        <CatalogComparisonViewMessage
          view={view}
          error={list.load.error}
          pageNumber={list.pageNumber}
          emptyKey="catalogComparison.planEmpty"
          idPrefix="settings-catalog-plan"
          onRetry={list.restart}
        />
      ) : (
        <>
          {hiddenCount > 0 ? (
            <p className={`text-sm ${MUTED_TEXT_CLASS}`}>
              {t("catalogComparison.planHiddenByFacets", {
                count: hiddenCount,
              })}
            </p>
          ) : null}
          {rows.length > 0 ? (
            <Table overflow="clip" layout="fixed" density="dense">
              <TableHeader>
                <TableRow className={HEADER_ROW_CLASS}>
                  <TableHead className={`w-[40%] ${HEAD_CLASS}`}>
                    {t("catalogComparison.columnOffer")}
                  </TableHead>
                  <TableHead className={HEAD_CLASS}>
                    {t("catalogComparison.columnLocalTitle")}
                  </TableHead>
                  <TableHead className={`w-[20%] ${HEAD_CLASS}`}>
                    {t("catalogComparison.columnResult")}
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map((row) => (
                  <TableRow
                    key={row.offerId}
                    id={selectorId("settings-catalog-plan-row", row.offerId)}
                    className={ROW_CLASS}
                  >
                    <TableCell>
                      <CatalogOfferCell offer={row} />
                    </TableCell>
                    <TableCell>
                      <CatalogLocalTitle
                        titleId={row.targetTitleId}
                        titles={page?.titles ?? new Map()}
                        facet={row.targetFacet}
                      />
                    </TableCell>
                    <TableCell>
                      <Badge tone={VERDICT_TONE[row.verdict]}>
                        {t(VERDICT_KEY[row.verdict])}
                      </Badge>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          ) : null}
        </>
      )}
      {pagerShown(view, list.pageNumber, page?.nextCursor ?? null) ? (
        <CatalogComparisonPager
          idPrefix="settings-catalog-plan"
          pageNumber={list.pageNumber}
          hasNext={Boolean(page?.nextCursor)}
          loading={list.load.loading}
          onPrevious={list.goPrevious}
          onNext={list.goNext}
        />
      ) : null}
    </div>
  );
}

type CatalogComparisonDialogProps = {
  /** The source whose comparison is open, or null when it is closed. */
  source: CatalogSource | null;
  onClose: () => void;
};

/**
 * The comparison of a source's active list with the local catalog, its
 * review queue, its decisions and its dry-run plan. Only the tab shown is
 * mounted, so only its list is read.
 */
export function CatalogComparisonDialog({
  source,
  onClose,
}: CatalogComparisonDialogProps) {
  const t = useTranslate();
  const [tab, setTab] = React.useState<ComparisonTab>("comparison");
  // Outlives the tabs, so a decision still in flight on one tab keeps its
  // key locked on the other.
  const [lock] = React.useState(createCatalogDecisionLock);
  const [shownSourceId, setShownSourceId] = React.useState(source?.id ?? null);
  // Another source opens on the comparison tab.
  if (shownSourceId !== (source?.id ?? null)) {
    setShownSourceId(source?.id ?? null);
    setTab("comparison");
  }

  return (
    <Dialog
      open={source !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        id="settings-catalog-comparison"
        className="max-h-[90vh] overflow-y-auto sm:max-w-6xl"
      >
        <DialogHeader>
          <DialogTitle>
            {t("catalogComparison.title", { name: source?.name ?? "" })}
          </DialogTitle>
          <DialogDescription>{t("catalogComparison.help")}</DialogDescription>
        </DialogHeader>
        {source ? (
          <Tabs
            value={tab}
            onValueChange={(value) => setTab(value as ComparisonTab)}
          >
            <TabsList>
              <TabsTrigger
                id="settings-catalog-comparison-tab-comparison"
                value="comparison"
              >
                {t("catalogComparison.tabComparison")}
              </TabsTrigger>
              <TabsTrigger
                id="settings-catalog-comparison-tab-review"
                value="review"
              >
                {t("catalogComparison.tabReview")}
              </TabsTrigger>
              <TabsTrigger
                id="settings-catalog-comparison-tab-decisions"
                value="decisions"
              >
                {t("catalogComparison.tabDecisions")}
              </TabsTrigger>
              <TabsTrigger
                id="settings-catalog-comparison-tab-plan"
                value="plan"
              >
                {t("catalogComparison.tabPlan")}
              </TabsTrigger>
            </TabsList>
            <TabsContent value="comparison">
              <ComparisonPanel source={source} />
            </TabsContent>
            <TabsContent value="review">
              <ReviewPanel source={source} lock={lock} />
            </TabsContent>
            <TabsContent value="decisions">
              <DecisionsPanel source={source} lock={lock} />
            </TabsContent>
            <TabsContent value="plan">
              <PlanPanel source={source} />
            </TabsContent>
          </Tabs>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
