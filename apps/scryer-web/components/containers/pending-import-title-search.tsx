import type { Ref } from "react";
import { Check, ScanSearch, TriangleAlert } from "lucide-react";

import { TitlePoster } from "@/components/title-poster";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useTranslate } from "@/lib/context/translate-context";
import type { PendingImportItem } from "@/lib/types";
import type { CandidateEvidence } from "@/lib/pending-import-review";
import { cn } from "@/lib/utils";
import { LoadingMark } from "@/components/common/loading-mark";

export type MetadataSearchResult = {
  tvdbId: string;
  smgId?: number | null;
  tmdbId?: number | null;
  externalIds?: Array<{ source: string; value: string }>;
  name: string;
  imdbId: string | null;
  slug: string | null;
  type: string | null;
  year: number | null;
  status: string | null;
  overview: string | null;
  popularity: number | null;
  posterUrl: string | null;
  language: string | null;
  runtimeMinutes: number | null;
  sortTitle: string | null;
  existingTitleId?: string | null;
};

export type PendingImportTitleSearchProps = {
  item: PendingImportItem;
  isBusy: boolean;
  searchQuery: string;
  searchYear: number | null;
  searchResults: MetadataSearchResult[];
  searchError: string | null;
  searching: boolean;
  onSearchQueryChange: (value: string) => void;
  onSearchYearChange: (value: number | null) => void;
  onResolve: (
    result: MetadataSearchResult,
    options?: { attachToExistingTitle?: boolean },
  ) => void;
  /** Review mode: the candidate Enter accepts. Not set in the list. */
  highlightedIndex?: number;
  /** Review mode: the facts shown with each candidate. */
  evidenceFor?: (result: MetadataSearchResult) => CandidateEvidence[];
  searchInputRef?: Ref<HTMLInputElement>;
};

/** Shortcut key shown beside the control it triggers. */
export const REVIEW_KBD_CLASS =
  "rounded-md border border-border bg-muted px-1.5 py-0.5 font-[family-name:var(--font-code)] text-[11px] leading-none text-muted-foreground";

// A reason is a sentence, not a tag: on a narrow screen it wraps inside the
// candidate instead of running past its edge.
const EVIDENCE_BADGE_CLASS =
  "max-w-full shrink justify-start whitespace-normal text-left [&>svg]:shrink-0";

function CandidateEvidenceBadge({ evidence }: { evidence: CandidateEvidence }) {
  const t = useTranslate();
  switch (evidence.kind) {
    case "PATH_ID":
      return (
        <Badge
          tone="positive"
          className={EVIDENCE_BADGE_CLASS}
          data-evidence={evidence.kind}
        >
          <Check aria-hidden="true" />
          {t("pendingImports.review.evidence.pathId", {
            id: `${evidence.source.toUpperCase()} ${evidence.value}`,
          })}
        </Badge>
      );
    case "YEAR_MATCH":
      return (
        <Badge
          tone="positive"
          className={EVIDENCE_BADGE_CLASS}
          data-evidence={evidence.kind}
        >
          <Check aria-hidden="true" />
          {t("pendingImports.review.evidence.yearMatch", {
            year: evidence.year,
          })}
        </Badge>
      );
    case "YEAR_DIFFERS":
      return (
        <Badge
          tone="warning"
          className={EVIDENCE_BADGE_CLASS}
          data-evidence={evidence.kind}
        >
          <TriangleAlert aria-hidden="true" />
          {t("pendingImports.review.evidence.yearDiffers", {
            candidate: evidence.candidateYear,
            file: evidence.fileYear,
          })}
        </Badge>
      );
    case "SCAN_RESULT":
      return (
        <Badge
          tone="info"
          className={EVIDENCE_BADGE_CLASS}
          data-evidence={evidence.kind}
        >
          <ScanSearch aria-hidden="true" />
          {t("pendingImports.review.evidence.scanResult")}
        </Badge>
      );
  }
}

/** Metadata title search for one pending import, with its match actions. */
export function PendingImportTitleSearch({
  item,
  isBusy,
  searchQuery,
  searchYear,
  searchResults,
  searchError,
  searching,
  onSearchQueryChange,
  onSearchYearChange,
  onResolve,
  highlightedIndex,
  evidenceFor,
  searchInputRef,
}: PendingImportTitleSearchProps) {
  const t = useTranslate();
  const reviewing = highlightedIndex !== undefined;

  return (
    <>
      <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
        <Input
          id={`pending-import-search-query-${item.id}`}
          ref={searchInputRef}
          aria-keyshortcuts={reviewing ? "S" : undefined}
          className="min-w-0 flex-1"
          value={searchQuery}
          onChange={(event) => onSearchQueryChange(event.target.value)}
          placeholder={t("pendingImports.searchPlaceholder")}
          aria-label={t("pendingImports.searchPlaceholder")}
          disabled={isBusy}
        />
        <div className="flex items-center gap-2">
          <Input
            id={`pending-import-search-year-${item.id}`}
            type="number"
            inputMode="numeric"
            min={1888}
            max={2100}
            className="w-28"
            value={searchYear == null ? "" : String(searchYear)}
            onChange={(event) => {
              const raw = event.target.value.trim();
              if (!raw) {
                onSearchYearChange(null);
                return;
              }
              const parsed = Number.parseInt(raw, 10);
              onSearchYearChange(Number.isNaN(parsed) ? null : parsed);
            }}
            placeholder={t("pendingImports.searchYearPlaceholder")}
            aria-label={t("pendingImports.searchYearLabel")}
            disabled={isBusy}
          />
          <Button
            type="button"
            size="sm"
            variant="ghost"
            id={`pending-import-search-year-clear-${item.id}`}
            onClick={() => onSearchYearChange(null)}
            disabled={isBusy || searchYear == null}
          >
            {t("pendingImports.searchYearClear")}
          </Button>
        </div>
      </div>

      <p
        className="text-xs text-muted-foreground"
        data-ui="pending-import-search-year-hint"
      >
        {t("pendingImports.searchYearHint")}
      </p>

      {searching ? (
        <div
          className="flex items-center gap-2 text-sm text-muted-foreground"
          data-ui="pending-import-search-pending"
        >
          <LoadingMark className="h-4 w-4" />
          {t("pendingImports.searching")}
        </div>
      ) : null}

      {!searching && searchError ? (
        <div
          className="text-sm text-destructive"
          data-ui="pending-import-search-error"
        >
          {t("pendingImports.searchRequestFailed", {
            error: searchError,
          })}
        </div>
      ) : null}

      {!searching &&
      !searchError &&
      searchQuery.trim() &&
      searchResults.length === 0 ? (
        <div
          className="text-sm text-muted-foreground"
          data-ui="pending-import-search-empty"
        >
          {t("pendingImports.noSearchResults")}
        </div>
      ) : null}

      <div className="space-y-3">
        {searchResults.map((result, index) => {
          const alreadyInLibrary = Boolean(result.existingTitleId);
          const highlighted = reviewing && index === highlightedIndex;
          const evidence = evidenceFor?.(result) ?? [];

          return (
            <div
              key={`${item.id}-${result.smgId ?? result.tvdbId ?? result.name}`}
              className={cn(
                "flex gap-3 rounded-lg border border-border bg-card/40 p-3",
                reviewing && "flex-wrap sm:flex-nowrap",
                highlighted &&
                  "border-[var(--scry-baccent)] bg-[rgba(var(--scry-accent-rgb),0.08)]",
              )}
              aria-current={highlighted ? "true" : undefined}
              data-ui="pending-import-search-result"
              data-pending-import-id={item.id}
              data-tvdb-id={result.tvdbId ?? ""}
              data-smg-id={result.smgId == null ? "" : String(result.smgId)}
              data-title-name={result.name}
              data-existing-title-id={result.existingTitleId ?? ""}
            >
              <div className="h-24 w-16 flex-none overflow-hidden rounded-md border border-border bg-muted">
                {result.posterUrl ? (
                  <TitlePoster src={result.posterUrl} alt={result.name} />
                ) : null}
              </div>
              <div className="min-w-0 flex-1 space-y-1">
                <div className="flex flex-wrap items-center gap-2">
                  {reviewing && index < 9 ? (
                    <kbd className={REVIEW_KBD_CLASS} aria-hidden="true">
                      {index + 1}
                    </kbd>
                  ) : null}
                  <span className="font-medium text-foreground">
                    {result.name}
                  </span>
                  {result.year ? (
                    <span className="text-xs text-muted-foreground">
                      {result.year}
                    </span>
                  ) : null}
                  <span className="text-xs text-muted-foreground">
                    {result.smgId != null
                      ? `SMG ${result.smgId}`
                      : `TVDB ${result.tvdbId}`}
                  </span>
                  {alreadyInLibrary ? (
                    <span
                      className="rounded-full border border-border bg-muted px-2 py-0.5 text-xs text-muted-foreground"
                      data-ui="pending-import-already-in-library"
                    >
                      {t("pendingImports.alreadyInLibrary")}
                    </span>
                  ) : null}
                </div>
                {result.status ? (
                  <div className="text-xs text-muted-foreground">
                    {result.status}
                  </div>
                ) : null}
                {result.overview ? (
                  <p className="line-clamp-3 text-sm text-muted-foreground">
                    {result.overview}
                  </p>
                ) : null}
                {evidence.length > 0 ? (
                  <div
                    className="flex flex-wrap gap-1.5 pt-1"
                    data-ui="pending-import-candidate-evidence"
                  >
                    {evidence.map((entry) => (
                      <CandidateEvidenceBadge
                        key={entry.kind}
                        evidence={entry}
                      />
                    ))}
                  </div>
                ) : null}
              </div>
              <div
                className={cn(
                  "flex flex-none items-start",
                  reviewing && "w-full sm:w-auto",
                )}
              >
                <Button
                  type="button"
                  size="sm"
                  id={`pending-import-search-${
                    alreadyInLibrary ? "attach" : "match"
                  }-${item.id}-${result.smgId ?? result.tvdbId}`}
                  data-ui={
                    alreadyInLibrary
                      ? "pending-import-search-attach"
                      : "pending-import-search-match"
                  }
                  variant={alreadyInLibrary ? "secondary" : "default"}
                  className={
                    reviewing ? "h-11 w-full sm:h-8 sm:w-auto" : undefined
                  }
                  aria-keyshortcuts={highlighted ? "Enter" : undefined}
                  onClick={() =>
                    void onResolve(
                      result,
                      alreadyInLibrary
                        ? { attachToExistingTitle: true }
                        : undefined,
                    )
                  }
                  disabled={isBusy}
                >
                  {alreadyInLibrary
                    ? t("pendingImports.attachToExistingTitle")
                    : t("pendingImports.match")}
                </Button>
              </div>
            </div>
          );
        })}
      </div>
    </>
  );
}
