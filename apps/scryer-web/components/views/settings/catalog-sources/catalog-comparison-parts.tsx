import { RefreshCw } from "lucide-react";
import type { ReactNode } from "react";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { facetById } from "@/lib/facets/registry";
import {
  type CatalogComparisonOffer,
  type CatalogComparisonState,
  type CatalogComparisonStatus,
  type CatalogComparisonView,
  type CatalogMatchCandidate,
  type CatalogMatchVerdict,
  type CatalogOfferDecision,
  type CatalogOfferKind,
  type CatalogTitleName,
  catalogEpisodeCode,
} from "@/lib/utils/catalog-comparison";
import {
  catalogEvidenceText,
  catalogSourceReasonText,
} from "@/lib/utils/catalog-source-error-message";
import { formatUiDateTime } from "@/lib/utils/date-format";

export const MUTED_TEXT_CLASS = "text-[var(--scry-muted3)]";

const STATUS_TONE: Record<
  CatalogComparisonStatus,
  "info" | "positive" | "negative"
> = {
  PENDING: "info",
  RUNNING: "info",
  COMPLETE: "positive",
  FAILED: "negative",
};

const STATUS_KEY: Record<CatalogComparisonStatus, string> = {
  PENDING: "catalogComparison.statusPending",
  RUNNING: "catalogComparison.statusRunning",
  COMPLETE: "catalogComparison.statusComplete",
  FAILED: "catalogComparison.statusFailed",
};

export const VERDICT_KEY: Record<CatalogMatchVerdict, string> = {
  OWNED: "catalogComparison.verdictOwned",
  MISSING: "catalogComparison.verdictMissing",
  VERSION_DIFFERS: "catalogComparison.verdictVersionDiffers",
  NOT_IN_CATALOG: "catalogComparison.verdictNotInCatalog",
  UNCERTAIN: "catalogComparison.verdictUncertain",
};

export const VERDICT_TONE: Record<
  CatalogMatchVerdict,
  "positive" | "warning" | "info" | "neutral"
> = {
  OWNED: "positive",
  MISSING: "warning",
  VERSION_DIFFERS: "info",
  NOT_IN_CATALOG: "neutral",
  UNCERTAIN: "warning",
};

export const DECISION_KEY: Record<CatalogOfferDecision, string> = {
  ACCEPT: "catalogComparison.decisionAccept",
  REJECT: "catalogComparison.decisionReject",
  IGNORE: "catalogComparison.decisionIgnore",
};

const KIND_KEY: Record<CatalogOfferKind, string> = {
  MOVIE: "catalogComparison.kindMovie",
  EPISODE: "catalogComparison.kindEpisode",
  UNKNOWN: "catalogComparison.kindUnknown",
};

/**
 * The comparison state a page came with: its status, its round and, once a
 * round failed, why. `onRecompute` queues a new round.
 */
export function CatalogComparisonStateSummary({
  state,
  partial,
  recomputing,
  onRecompute,
}: {
  state: CatalogComparisonState;
  partial: boolean;
  recomputing: boolean;
  onRecompute: () => void;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  return (
    <div className="flex flex-col gap-2 rounded-[10px] border border-[var(--scry-border3)] bg-[var(--scry-inset)] p-3 text-sm sm:flex-row sm:items-start sm:justify-between">
      <div className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
        <div className="flex flex-wrap items-center gap-2">
          <Badge tone={STATUS_TONE[state.status]}>
            {t(STATUS_KEY[state.status])}
          </Badge>
          <span>
            {state.completedAt
              ? t("catalogComparison.roundCompleted", {
                  run: state.run,
                  date: formatUiDateTime(state.completedAt, dateTimeFormat, {
                    fallback: state.completedAt,
                  }),
                })
              : t("catalogComparison.roundNotCompleted", { run: state.run })}
          </span>
        </div>
        {state.status === "FAILED" && state.failureReason ? (
          <div className="text-[var(--scry-danger-text)]">
            {catalogSourceReasonText(state.failureReason, t)}
          </div>
        ) : null}
        {partial ? <div>{t("catalogComparison.partial")}</div> : null}
      </div>
      <Button
        id="settings-catalog-comparison-recompute"
        type="button"
        variant="outline"
        size="sm"
        disabled={recomputing}
        onClick={onRecompute}
      >
        <RefreshCw className="h-4 w-4" />
        {t("catalogComparison.recompute")}
      </Button>
    </div>
  );
}

/** The offer as the list names it: its text fields, never a stream URL. */
export function CatalogOfferCell({ offer }: { offer: CatalogComparisonOffer }) {
  const t = useTranslate();
  const details = [
    offer.year === null ? null : String(offer.year),
    catalogEpisodeCode(offer),
    t(KIND_KEY[offer.kind]),
    offer.resolution,
    offer.videoCodec,
  ].filter((detail): detail is string => detail !== null && detail !== "");
  return (
    <div className="min-w-0 space-y-1">
      <div className="break-words font-medium text-[var(--scry-ink)]">
        {offer.title}
      </div>
      <div className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
        {details.join(" · ")}
      </div>
    </div>
  );
}

/** The facet a local title belongs to, said whether or not it is hidden. */
function FacetBadge({ facet }: { facet: string | null }) {
  const t = useTranslate();
  const definition = facet ? facetById(facet) : undefined;
  if (!definition) return null;
  return <Badge tone="neutral">{t(definition.navLabelKey)}</Badge>;
}

/** A local title by id, with its name once the page's titles were read. */
export function CatalogLocalTitle({
  titleId,
  titles,
  facet,
}: {
  titleId: string | null;
  titles: ReadonlyMap<string, CatalogTitleName>;
  /** The facet the server names; otherwise the title's own. */
  facet?: string | null;
}) {
  const t = useTranslate();
  if (titleId === null) {
    return (
      <span className={MUTED_TEXT_CLASS}>
        {t("catalogComparison.noLocalTitle")}
      </span>
    );
  }
  const title = titles.get(titleId);
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2">
      <span className="break-words text-[var(--scry-ink2)]">
        {title
          ? title.year === null
            ? title.name
            : `${title.name} (${title.year})`
          : t("catalogComparison.unknownTitle", { id: titleId })}
      </span>
      <FacetBadge facet={facet ?? title?.facet ?? null} />
    </div>
  );
}

/**
 * The candidates the comparison considered, each with the evidence that made
 * it one and its score, as the server sent them.
 */
export function CatalogCandidateList({
  candidates,
  titles,
  renderAction,
}: {
  candidates: readonly CatalogMatchCandidate[];
  titles: ReadonlyMap<string, CatalogTitleName>;
  renderAction?: (candidate: CatalogMatchCandidate) => ReactNode;
}) {
  const t = useTranslate();
  if (candidates.length === 0) {
    return (
      <span className={MUTED_TEXT_CLASS}>
        {t("catalogComparison.noCandidates")}
      </span>
    );
  }
  return (
    <ul className="space-y-2">
      {candidates.map((candidate) => (
        <li
          key={candidate.titleId}
          className="flex flex-col gap-1 sm:flex-row sm:items-center sm:justify-between"
        >
          <div className="min-w-0 space-y-0.5">
            <CatalogLocalTitle titleId={candidate.titleId} titles={titles} />
            <div className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
              {catalogEvidenceText(candidate.reason, t)} ·{" "}
              {t("catalogComparison.candidateScore", {
                score: candidate.score,
              })}
            </div>
          </div>
          {renderAction ? renderAction(candidate) : null}
        </li>
      ))}
    </ul>
  );
}

/**
 * The message a comparison view shows instead of rows: loading, a failed
 * read with its retry, a source with no active list, a plan waiting for the
 * comparison, or nothing to list.
 */
export function CatalogComparisonViewMessage({
  view,
  error,
  pageNumber,
  emptyKey,
  idPrefix,
  onRetry,
}: {
  view: Exclude<CatalogComparisonView, "rows">;
  error: string | null;
  pageNumber: number;
  emptyKey: string;
  idPrefix: string;
  onRetry: () => void;
}) {
  const t = useTranslate();
  if (view === "error") {
    return (
      <div
        role="alert"
        className="flex flex-col gap-3 text-sm text-[var(--scry-danger-text)] sm:flex-row sm:items-center sm:justify-between"
      >
        <span>{error}</span>
        <Button
          id={`${idPrefix}-retry`}
          type="button"
          variant="outline"
          size="sm"
          onClick={onRetry}
        >
          {t("label.retry")}
        </Button>
      </div>
    );
  }
  const key =
    view === "loading"
      ? "label.loading"
      : view === "noSnapshot"
        ? "catalogComparison.noSnapshot"
        : view === "incomplete"
          ? "catalogComparison.planIncomplete"
          : pageNumber > 1
            ? "catalogComparison.emptyPage"
            : emptyKey;
  return <p className={`text-sm ${MUTED_TEXT_CLASS}`}>{t(key)}</p>;
}

/** Previous and next page, with the page number. */
export function CatalogComparisonPager({
  idPrefix,
  pageNumber,
  hasNext,
  loading,
  onPrevious,
  onNext,
}: {
  idPrefix: string;
  pageNumber: number;
  hasNext: boolean;
  loading: boolean;
  onPrevious: () => void;
  onNext: () => void;
}) {
  const t = useTranslate();
  return (
    <div className="flex items-center justify-between gap-3">
      <p className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
        {t("catalogSources.pageNumber", { page: pageNumber })}
      </p>
      <div className="flex items-center gap-2">
        <Button
          id={`${idPrefix}-previous-page`}
          type="button"
          variant="secondary"
          size="sm"
          disabled={pageNumber <= 1 || loading}
          onClick={onPrevious}
        >
          {t("pendingImports.prev")}
        </Button>
        <Button
          id={`${idPrefix}-next-page`}
          type="button"
          variant="secondary"
          size="sm"
          disabled={!hasNext || loading}
          onClick={onNext}
        >
          {t("pendingImports.next")}
        </Button>
      </div>
    </div>
  );
}
