import * as React from "react";
import {
  ArrowLeft,
  BookOpen,
  ChevronDown,
  CircleHelp,
  HardDrive,
  History,
  TriangleAlert,
} from "lucide-react";
import { Link } from "react-router";

import { LoadingMark } from "@/components/common/loading-mark";
import {
  PendingImportEpisodeBinding,
  type PendingImportEpisodeBindingProps,
} from "@/components/containers/pending-import-episode-binding";
import {
  PendingImportTitleSearch,
  REVIEW_KBD_CLASS,
  type MetadataSearchResult,
  type PendingImportTitleSearchProps,
} from "@/components/containers/pending-import-title-search";
import { Button } from "@/components/ui/button";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import { RequestQueueFact } from "@/components/views/request-queue-card";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import {
  candidateEvidence,
  describePendingImportDecision,
  externalIdsInPath,
  pendingImportReasonLabel,
  reviewKeyAction,
  splitPendingImportPath,
  type ReviewKeyAction,
} from "@/lib/pending-import-review";
import type { PendingImportItem } from "@/lib/types";
import { formatBytes } from "@/lib/utils/activity-utils";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  PANEL_BODY_CLASS,
  PANEL_CLASS,
  PANEL_HEADER_CLASS,
  PANEL_TITLE_CLASS,
} from "@/lib/utils/panel-styles";

export type PendingImportReviewProps = {
  /** The item under review, when the current page has one available. */
  item: PendingImportItem | null;
  pageLoading: boolean;
  /** 1-based place of the item in the whole queue. */
  position: number;
  total: number;
  hasPrevious: boolean;
  hasNext: boolean;
  libraryLabel: string;
  knownTitleHref: string | null;
  knownTitleLabel: string;
  /** `clickDetail` is the click count of the mouse event, when there is one. */
  onPrevious: (clickDetail?: number) => void;
  onSkip: (clickDetail?: number) => void;
  onExit: () => void;
  /** Whether the person may match this item's library to a title at all. */
  canDecideTitle: boolean;
  onMarkUnknown: (item: PendingImportItem) => void;
  onShowInList: (item: PendingImportItem) => void;
  /**
   * Binds the scanner's suggested episodes without opening the picker. It
   * names the item the suggestion was shown for; the owner of the preview
   * decides which episodes that is.
   */
  onAcceptSuggestion: (itemId: string) => void;
} & Omit<
  PendingImportTitleSearchProps,
  "item" | "highlightedIndex" | "evidenceFor" | "searchInputRef"
> &
  Omit<PendingImportEpisodeBindingProps, "item">;

// A dialog, menu or popup that owns the keyboard while it is open.
const OVERLAY_SELECTOR =
  '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"]';
const EDITABLE_SELECTOR =
  'input, textarea, select, [contenteditable="true"], [role="textbox"], [role="combobox"]';
const CONTROL_SELECTOR =
  'button, a[href], summary, [role="button"], [role="checkbox"], [role="switch"], [role="tab"]';

const SECTION_LABEL_CLASS = "text-[13px] font-semibold text-[var(--scry-ink2)]";
const INSET_CLASS =
  "rounded-[10px] border border-[var(--scry-border3)] bg-[var(--scry-inset)] px-3 py-2";

/**
 * One pending import at a time: what is known about the file on one side, the
 * decision on the other. It decides identity in the catalog only; nothing here
 * moves, renames or deletes a file.
 */
export function PendingImportReview({
  item,
  pageLoading,
  position,
  total,
  hasPrevious,
  hasNext,
  libraryLabel,
  knownTitleHref,
  knownTitleLabel,
  onPrevious,
  onSkip,
  onExit,
  canDecideTitle,
  onMarkUnknown,
  onShowInList,
  onAcceptSuggestion,
  isBusy,
  isResolving,
  searchQuery,
  searchYear,
  searchResults,
  searchError,
  searching,
  onSearchQueryChange,
  onSearchYearChange,
  onResolve,
  bindingLoading,
  bindingError,
  bindingPreview,
  bindingGroups,
  expandedBindingSeasonKeys,
  selectedEpisodeIds,
  formatBindingEpisodeDisplay,
  onBind,
  onToggleEpisodeSelection,
  onSetSelectedEpisodeIds,
  onSetExpandedBindingSeasonKeys,
}: PendingImportReviewProps) {
  const t = useTranslate();
  const dateFormat = useUiDateTimeFormat();
  const headingRef = React.useRef<HTMLHeadingElement>(null);
  const searchInputRef = React.useRef<HTMLInputElement>(null);
  const itemId = item?.id ?? null;
  const controlsBusy = isBusy || item === null;
  const decision = item ? describePendingImportDecision(item) : null;
  const kind = decision?.kind ?? null;
  const titleDecidable = kind === "title" && canDecideTitle;

  // The highlight belongs to one list of results: a new list starts at its
  // first candidate without an effect having to reset it.
  const [highlight, setHighlight] = React.useState<{
    results: MetadataSearchResult[];
    index: number;
  }>({ results: searchResults, index: 0 });
  const highlightedIndex =
    searchResults.length === 0
      ? -1
      : Math.min(
          highlight.results === searchResults ? highlight.index : 0,
          searchResults.length - 1,
        );
  const moveHighlight = (index: number) => {
    if (index < 0 || index >= searchResults.length) {
      return false;
    }
    setHighlight({ results: searchResults, index });
    return true;
  };

  const suggestedEpisodes = React.useMemo(() => {
    if (!bindingPreview) {
      return [];
    }
    const suggested = new Set(bindingPreview.file.suggestedEpisodeIds);
    return bindingPreview.availableEpisodes.filter((episode) =>
      suggested.has(episode.id),
    );
  }, [bindingPreview]);
  const [pickerOpenFor, setPickerOpenFor] = React.useState<string | null>(null);
  const pickerOpen =
    pickerOpenFor === itemId ||
    (bindingPreview !== null && suggestedEpisodes.length === 0);

  React.useEffect(() => {
    if (itemId) {
      headingRef.current?.focus({ preventScroll: true });
    }
  }, [itemId]);

  React.useEffect(() => {
    if (highlightedIndex < 0) {
      return;
    }
    document
      .querySelector(
        '[data-ui="pending-import-search-result"][aria-current="true"]',
      )
      ?.scrollIntoView({ block: "nearest" });
  }, [highlightedIndex, itemId]);

  const runAction = (action: ReviewKeyAction): boolean => {
    switch (action.type) {
      case "EXIT":
        onExit();
        return true;
      case "BLUR":
        if (document.activeElement instanceof HTMLElement) {
          document.activeElement.blur();
        }
        return true;
      case "NEXT":
        if (hasNext) onSkip();
        return hasNext;
      case "PREVIOUS":
        if (hasPrevious) onPrevious();
        return hasPrevious;
      case "MARK_UNKNOWN":
        if (!item || item.status !== "PENDING") return false;
        onMarkUnknown(item);
        return true;
      case "FOCUS_SEARCH":
        if (!titleDecidable || !searchInputRef.current) return false;
        searchInputRef.current.focus();
        searchInputRef.current.select();
        return true;
      case "HIGHLIGHT_NEXT":
        return titleDecidable && moveHighlight(highlightedIndex + 1);
      case "HIGHLIGHT_PREVIOUS":
        return titleDecidable && moveHighlight(highlightedIndex - 1);
      case "HIGHLIGHT":
        return titleDecidable && moveHighlight(action.index);
      case "ACCEPT": {
        if (kind === "title") {
          if (!titleDecidable) return false;
          const candidate = searchResults[highlightedIndex];
          if (!candidate || searching) return false;
          onResolve(
            candidate,
            candidate.existingTitleId
              ? { attachToExistingTitle: true }
              : undefined,
          );
          return true;
        }
        if (
          kind === "episode" &&
          item &&
          suggestedEpisodes.length > 0 &&
          !pickerOpen
        ) {
          onAcceptSuggestion(item.id);
          return true;
        }
        return false;
      }
    }
  };

  const onKeyDown = React.useEffectEvent((event: KeyboardEvent) => {
    if (event.defaultPrevented || event.repeat) {
      return;
    }
    const target = event.target instanceof Element ? event.target : null;
    const action = reviewKeyAction(event, {
      typing: Boolean(target?.closest(EDITABLE_SELECTOR)),
      onControl: Boolean(target?.closest(CONTROL_SELECTOR)),
      overlayOpen: document.querySelector(OVERLAY_SELECTOR) !== null,
      busy: controlsBusy,
    });
    if (action && runAction(action)) {
      event.preventDefault();
    }
  });
  React.useEffect(() => {
    const listener = (event: KeyboardEvent) => onKeyDown(event);
    document.addEventListener("keydown", listener);
    return () => document.removeEventListener("keydown", listener);
  }, []);

  const pathParts = item ? splitPendingImportPath(item.path) : null;
  const pathIds = item ? externalIdsInPath(item.path) : [];
  const sizeBytes = item?.sizeBytes ?? bindingPreview?.file.sizeBytes ?? null;
  const parsedFile = kind === "episode" ? bindingPreview?.file : undefined;
  const parsedHints = parsedFile
    ? [
        parsedFile.parsedSeason != null
          ? t("pendingImports.parsedHintSeason", {
              season: parsedFile.parsedSeason,
            })
          : "",
        parsedFile.parsedEpisodes.length > 0
          ? t("pendingImports.parsedHintEpisodes", {
              episodes: parsedFile.parsedEpisodes.join(", "),
            })
          : "",
        parsedFile.parsedAbsoluteNumbers.length > 0
          ? t("pendingImports.parsedHintAbsolute", {
              absolute: parsedFile.parsedAbsoluteNumbers.join(", "),
            })
          : "",
      ].join("")
    : "";
  const positionLabel = t("pendingImports.review.position", {
    current: position,
    total,
  });

  const highlightedCandidate = titleDecidable
    ? searchResults[highlightedIndex]
    : undefined;

  return (
    <div className="space-y-4" data-ui="pending-import-review">
      <p className="sr-only" aria-live="polite">
        {item ? `${positionLabel}: ${item.displayName}` : ""}
      </p>
      {/* The arrows and the digits move a highlight, not the focus. */}
      <p
        className="sr-only"
        aria-live="polite"
        data-ui="pending-import-review-candidate-announcement"
      >
        {highlightedCandidate
          ? t("pendingImports.review.candidateAnnouncement", {
              current: highlightedIndex + 1,
              total: searchResults.length,
              name: highlightedCandidate.year
                ? `${highlightedCandidate.name} (${highlightedCandidate.year})`
                : highlightedCandidate.name,
            })
          : ""}
      </p>

      <div className="flex flex-wrap items-center gap-3 rounded-lg border border-border p-3 text-sm">
        <Button
          type="button"
          id="pending-import-review-exit"
          size="sm"
          variant="ghost"
          className="h-11 sm:h-8"
          aria-keyshortcuts="Escape"
          onClick={onExit}
        >
          <ArrowLeft aria-hidden="true" />
          {t("pendingImports.review.backToList")}
        </Button>
        <span
          className="font-medium tabular-nums text-foreground"
          data-ui="pending-import-review-position"
        >
          {item ? positionLabel : null}
        </span>
        <div className="flex w-full gap-2 sm:ml-auto sm:w-auto">
          <Button
            type="button"
            id="pending-import-review-previous"
            size="sm"
            variant="outline"
            className="h-11 flex-1 sm:h-8 sm:flex-none"
            aria-keyshortcuts="K"
            disabled={!hasPrevious || controlsBusy}
            onClick={(event) => onPrevious(event.detail)}
          >
            {t("pendingImports.prev")}
          </Button>
          <Button
            type="button"
            id="pending-import-review-skip"
            size="sm"
            variant="outline"
            className="h-11 flex-1 sm:h-8 sm:flex-none"
            aria-keyshortcuts="J"
            disabled={!hasNext || controlsBusy}
            onClick={(event) => onSkip(event.detail)}
          >
            {t("pendingImports.review.skip")}
          </Button>
        </div>
      </div>

      {item && pathParts ? (
        <div className="grid gap-4 lg:grid-cols-[minmax(0,5fr)_minmax(0,7fr)] lg:items-start">
          <section
            className={PANEL_CLASS}
            aria-labelledby="pending-import-review-dossier-title"
            data-ui="pending-import-review-dossier"
            data-pending-import-id={item.id}
          >
            <div className={PANEL_HEADER_CLASS}>
              <p className="text-xs text-[var(--scry-muted3)]">
                {t("pendingImports.review.dossierTitle")}
              </p>
              <h2
                ref={headingRef}
                id="pending-import-review-dossier-title"
                tabIndex={-1}
                className={`${PANEL_TITLE_CLASS} mt-1 break-words outline-none`}
              >
                {item.displayName}
              </h2>
            </div>
            <div className={`${PANEL_BODY_CLASS} space-y-4 text-sm`}>
              <p
                className="flex items-start gap-2 rounded-[10px] border border-[var(--scry-warning-border)] bg-[var(--scry-warning-bg)] px-3 py-2 text-[var(--scry-warning-text)]"
                data-ui="pending-import-review-reason"
                data-reason={item.reason}
              >
                <TriangleAlert
                  className="mt-0.5 h-4 w-4 shrink-0"
                  aria-hidden="true"
                />
                <span>{pendingImportReasonLabel(item.reason, t)}</span>
              </p>

              <div>
                <span className="font-medium text-foreground">
                  {t("pendingImports.path")}:
                </span>{" "}
                <span className="break-all font-[family-name:var(--font-code)] text-muted-foreground">
                  {pathParts.folder}
                  <span className="text-foreground">{pathParts.name}</span>
                </span>
              </div>

              {item.titleId ? (
                <div data-ui="pending-import-review-known-title">
                  <span className="font-medium text-foreground">
                    {t("pendingImports.knownTitle")}
                  </span>{" "}
                  {knownTitleHref ? (
                    <Link
                      to={knownTitleHref}
                      className="break-words text-foreground underline-offset-4 hover:underline"
                    >
                      {knownTitleLabel}
                    </Link>
                  ) : (
                    <span className="break-words text-muted-foreground">
                      {knownTitleLabel}
                    </span>
                  )}
                </div>
              ) : null}

              <div className="grid gap-2 text-xs text-[var(--scry-muted3)] sm:grid-cols-2">
                <RequestQueueFact icon={BookOpen} label={t("nav.library")}>
                  {libraryLabel}
                </RequestQueueFact>
                <RequestQueueFact
                  icon={History}
                  label={t("pendingImports.review.queuedSince")}
                >
                  {formatUiDateTime(item.createdAt, dateFormat, {
                    fallback: "—",
                  })}
                </RequestQueueFact>
                {sizeBytes != null ? (
                  <RequestQueueFact
                    icon={HardDrive}
                    label={t("title.table.size")}
                  >
                    {formatBytes(sizeBytes)}
                  </RequestQueueFact>
                ) : null}
              </div>

              {item.query.trim() ||
              typeof item.yearHint === "number" ||
              pathIds.length > 0 ||
              parsedHints ? (
                <div className="space-y-2" data-ui="pending-import-review-read">
                  <h3 className={SECTION_LABEL_CLASS}>
                    {t("pendingImports.review.scannerRead")}
                  </h3>
                  <dl className={`${INSET_CLASS} space-y-1.5 text-xs`}>
                    {item.query.trim() ? (
                      <div className="flex gap-2">
                        <dt className="shrink-0 text-[var(--scry-muted3)]">
                          {t("pendingImports.review.readQuery")}
                        </dt>
                        <dd className="min-w-0 break-words text-[var(--scry-ink2)]">
                          {item.query.trim()}
                        </dd>
                      </div>
                    ) : null}
                    {typeof item.yearHint === "number" ? (
                      <div className="flex gap-2">
                        <dt className="shrink-0 text-[var(--scry-muted3)]">
                          {t("pendingImports.searchYearLabel")}
                        </dt>
                        <dd className="tabular-nums text-[var(--scry-ink2)]">
                          {item.yearHint}
                        </dd>
                      </div>
                    ) : null}
                    {pathIds.length > 0 ? (
                      <div className="flex gap-2">
                        <dt className="shrink-0 text-[var(--scry-muted3)]">
                          {t("pendingImports.review.readPathId")}
                        </dt>
                        <dd className="min-w-0 break-words font-[family-name:var(--font-code)] text-[var(--scry-ink2)]">
                          {pathIds
                            .map(
                              (id) => `${id.source.toUpperCase()} ${id.value}`,
                            )
                            .join(" · ")}
                        </dd>
                      </div>
                    ) : null}
                    {parsedHints ? (
                      <div className="flex gap-2">
                        <dt className="shrink-0 text-[var(--scry-muted3)]">
                          {t("pendingImports.parsedHints")}
                        </dt>
                        <dd className="min-w-0 break-words text-[var(--scry-ink2)]">
                          {parsedHints.trim()}
                        </dd>
                      </div>
                    ) : null}
                  </dl>
                </div>
              ) : null}

              {item.searchAttempts.length > 0 ? (
                <div
                  className="space-y-2"
                  data-ui="pending-import-review-attempts"
                >
                  <h3 className={SECTION_LABEL_CLASS}>
                    {t("pendingImports.review.scannerSearches")}
                  </h3>
                  <ul className="space-y-2 text-xs">
                    {item.searchAttempts.map((attempt, index) => (
                      <li
                        key={`${index}-${attempt.query}`}
                        className={INSET_CLASS}
                      >
                        <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
                          <span className="min-w-0 break-words font-[family-name:var(--font-code)] text-[var(--scry-ink2)]">
                            {attempt.query}
                          </span>
                          <span className="shrink-0 tabular-nums text-[var(--scry-muted3)]">
                            {attempt.resultCount === 0
                              ? t("pendingImports.review.attemptNoResults")
                              : attempt.resultCount === 1
                                ? t("pendingImports.review.attemptResultsOne")
                                : t(
                                    "pendingImports.review.attemptResultsOther",
                                    { count: attempt.resultCount },
                                  )}
                          </span>
                        </div>
                        {attempt.topResults.length > 0 ? (
                          <div className="mt-1 break-words text-[var(--scry-muted3)]">
                            {attempt.topResults.join(" · ")}
                          </div>
                        ) : null}
                      </li>
                    ))}
                  </ul>
                </div>
              ) : null}
            </div>
          </section>

          <section
            className={PANEL_CLASS}
            aria-labelledby="pending-import-review-decision-title"
            data-ui="pending-import-review-decision"
            data-decision-kind={kind ?? ""}
          >
            <div className={PANEL_HEADER_CLASS}>
              <h2
                id="pending-import-review-decision-title"
                className={PANEL_TITLE_CLASS}
              >
                {kind === "title"
                  ? t("pendingImports.review.titleQuestion")
                  : kind === "episode"
                    ? t("pendingImports.review.episodeQuestion")
                    : t("pendingImports.review.otherQuestion")}
              </h2>
            </div>
            <div className={`${PANEL_BODY_CLASS} space-y-3 text-sm`}>
              {kind === "title" && !titleDecidable ? (
                <p
                  className={`${INSET_CLASS} flex items-start gap-2 text-muted-foreground`}
                  data-ui="pending-import-review-permission-missing"
                >
                  <TriangleAlert
                    className="mt-0.5 h-4 w-4 shrink-0"
                    aria-hidden="true"
                  />
                  {t("pendingImports.review.titlePermissionMissing", {
                    permission: t("permissions.MANAGE_TITLES"),
                  })}
                </p>
              ) : null}
              {titleDecidable ? (
                <PendingImportTitleSearch
                  item={item}
                  isBusy={isBusy}
                  searchQuery={searchQuery}
                  searchYear={searchYear}
                  searchResults={searchResults}
                  searchError={searchError}
                  searching={searching}
                  onSearchQueryChange={onSearchQueryChange}
                  onSearchYearChange={onSearchYearChange}
                  onResolve={onResolve}
                  highlightedIndex={highlightedIndex}
                  evidenceFor={(result) => candidateEvidence(item, result)}
                  searchInputRef={searchInputRef}
                />
              ) : null}

              {kind === "episode" ? (
                <>
                  {bindingLoading ? (
                    <div className="flex items-center gap-2 text-sm text-muted-foreground">
                      <LoadingMark className="h-4 w-4" />
                      {t("pendingImports.loadingEpisodeBindings")}
                    </div>
                  ) : null}
                  {bindingError ? (
                    <div className="text-sm text-destructive">
                      {bindingError}
                    </div>
                  ) : null}
                  {bindingPreview ? (
                    <>
                      <div
                        className={`${INSET_CLASS} space-y-3`}
                        data-ui="pending-import-review-suggestion"
                      >
                        <h3 className={SECTION_LABEL_CLASS}>
                          {t("pendingImports.review.scannerSuggestion")}
                        </h3>
                        {suggestedEpisodes.length > 0 ? (
                          <>
                            <ul className="space-y-1">
                              {suggestedEpisodes.map((episode) => {
                                const display =
                                  formatBindingEpisodeDisplay(episode);
                                return (
                                  <li key={episode.id} className="break-words">
                                    {display.showSeparateLabel ? (
                                      <>
                                        <span className="font-medium text-foreground">
                                          {display.key}
                                        </span>
                                        <span className="ml-2 text-muted-foreground">
                                          {display.label}
                                        </span>
                                      </>
                                    ) : (
                                      <span className="font-medium text-foreground">
                                        {display.key ?? display.label}
                                      </span>
                                    )}
                                  </li>
                                );
                              })}
                            </ul>
                            <Button
                              type="button"
                              id={`pending-import-review-accept-${item.id}`}
                              className="h-11 w-full sm:h-9 sm:w-auto"
                              aria-keyshortcuts={
                                pickerOpen ? undefined : "Enter"
                              }
                              disabled={isBusy}
                              onClick={() => onAcceptSuggestion(item.id)}
                            >
                              {isResolving ? (
                                <LoadingMark className="h-4 w-4" />
                              ) : null}
                              {t("pendingImports.review.acceptSuggestion")}
                            </Button>
                          </>
                        ) : (
                          <p className="text-muted-foreground">
                            {t("pendingImports.review.noSuggestion")}
                          </p>
                        )}
                      </div>

                      <Collapsible
                        open={pickerOpen}
                        onOpenChange={(open) =>
                          setPickerOpenFor(open ? item.id : null)
                        }
                        className="space-y-3"
                      >
                        {suggestedEpisodes.length > 0 ? (
                          <CollapsibleTrigger asChild>
                            <button
                              type="button"
                              id={`pending-import-review-choose-${item.id}`}
                              className="flex min-h-11 items-center gap-2 text-left text-sm font-medium text-foreground sm:min-h-0"
                            >
                              <ChevronDown
                                className={`h-4 w-4 shrink-0 transition-transform ${
                                  pickerOpen ? "rotate-0" : "-rotate-90"
                                }`}
                                aria-hidden="true"
                              />
                              {t("pendingImports.review.chooseOther")}
                            </button>
                          </CollapsibleTrigger>
                        ) : null}
                        <CollapsibleContent className="space-y-3">
                          <PendingImportEpisodeBinding
                            item={item}
                            isBusy={isBusy}
                            isResolving={isResolving}
                            bindingLoading={false}
                            bindingError={null}
                            bindingPreview={bindingPreview}
                            bindingGroups={bindingGroups}
                            expandedBindingSeasonKeys={
                              expandedBindingSeasonKeys
                            }
                            selectedEpisodeIds={selectedEpisodeIds}
                            formatBindingEpisodeDisplay={
                              formatBindingEpisodeDisplay
                            }
                            onBind={onBind}
                            onToggleEpisodeSelection={onToggleEpisodeSelection}
                            onSetSelectedEpisodeIds={onSetSelectedEpisodeIds}
                            onSetExpandedBindingSeasonKeys={
                              onSetExpandedBindingSeasonKeys
                            }
                          />
                        </CollapsibleContent>
                      </Collapsible>
                    </>
                  ) : null}
                </>
              ) : null}

              {kind === "other" ? (
                <div
                  className="space-y-3"
                  data-ui="pending-import-review-other"
                >
                  <p className="text-muted-foreground">
                    {t("pendingImports.review.otherHelp")}
                  </p>
                  <Button
                    type="button"
                    id={`pending-import-review-show-in-list-${item.id}`}
                    variant="outline"
                    className="h-11 w-full sm:h-9 sm:w-auto"
                    onClick={() => onShowInList(item)}
                  >
                    {t("pendingImports.review.showInList")}
                  </Button>
                </div>
              ) : null}
            </div>
          </section>
        </div>
      ) : pageLoading ? (
        <div
          className={`${PANEL_CLASS} flex items-center gap-2 p-5 text-sm text-muted-foreground`}
          data-ui="pending-import-review-loading"
        >
          <LoadingMark className="h-4 w-4" />
          {t("pendingImports.loading")}
        </div>
      ) : null}

      {item ? (
        <div className="flex flex-wrap items-center gap-3 rounded-lg border border-border p-3 text-sm">
          {item.status === "PENDING" ? (
            <Button
              type="button"
              id={`pending-import-review-unknown-${item.id}`}
              variant="outline"
              className="h-11 w-full sm:h-9 sm:w-auto"
              aria-keyshortcuts="U"
              disabled={isBusy}
              onClick={() => onMarkUnknown(item)}
            >
              <CircleHelp aria-hidden="true" />
              {t("pendingImports.review.markUnknown")}
            </Button>
          ) : null}
          <dl
            className="ml-auto hidden flex-wrap items-center justify-end gap-x-4 gap-y-2 text-xs text-muted-foreground md:flex"
            aria-label={t("pendingImports.review.shortcuts")}
            data-ui="pending-import-review-shortcuts"
          >
            <Shortcut keys={["J", "K"]}>
              {t("pendingImports.review.shortcutItem")}
            </Shortcut>
            {titleDecidable ? (
              <Shortcut keys={["↑", "↓", "1–9"]}>
                {t("pendingImports.review.shortcutCandidate")}
              </Shortcut>
            ) : null}
            {titleDecidable || kind === "episode" ? (
              <Shortcut keys={["Enter"]}>
                {t("pendingImports.review.shortcutAccept")}
              </Shortcut>
            ) : null}
            {titleDecidable ? (
              <Shortcut keys={["S"]}>{t("label.search")}</Shortcut>
            ) : null}
            <Shortcut keys={["U"]}>
              {t("pendingImports.review.shortcutUnknown")}
            </Shortcut>
            <Shortcut keys={["Esc"]}>
              {t("pendingImports.review.backToList")}
            </Shortcut>
          </dl>
        </div>
      ) : null}
    </div>
  );
}

function Shortcut({
  keys,
  children,
}: {
  keys: string[];
  children: React.ReactNode;
}) {
  return (
    <div className="flex items-center gap-1.5">
      <dt className="flex items-center gap-1">
        {keys.map((key) => (
          <kbd key={key} className={REVIEW_KBD_CLASS}>
            {key}
          </kbd>
        ))}
      </dt>
      <dd>{children}</dd>
    </div>
  );
}
