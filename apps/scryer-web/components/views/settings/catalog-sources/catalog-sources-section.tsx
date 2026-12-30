import {
  Archive,
  ArchiveRestore,
  Edit,
  GitCompare,
  History,
  Plus,
  RefreshCw,
  Upload,
} from "lucide-react";

import { AddNewButton } from "@/components/common/add-new-button";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { CheckboxField } from "@/components/ui/checkbox";
import { IconButton } from "@/components/ui/icon-button";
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
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { accountSummary } from "@/lib/utils/catalog-source-accounts";
import { catalogSourceReasonText } from "@/lib/utils/catalog-source-error-message";
import {
  type CatalogListLoad,
  type CatalogSource,
  type CatalogSourceListItem,
  catalogListView,
  catalogPagerShown,
} from "@/lib/utils/catalog-sources";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { selectorId } from "@/lib/utils/dom-ids";

const PANEL_CLASS =
  "overflow-hidden rounded-[14px] border border-[var(--scry-border)] bg-[var(--scry-surf)] shadow-[0_10px_24px_rgba(0,0,0,0.16)]";
const PANEL_HEADER_CLASS =
  "flex flex-col gap-3 border-b border-[var(--scry-border3)] bg-[linear-gradient(180deg,rgba(255,255,255,0.035),rgba(255,255,255,0))] px-4 py-3 sm:flex-row sm:items-center sm:justify-between";
const MUTED_TEXT_CLASS = "text-[var(--scry-muted3)]";
const STATE_TEXT_CLASS = `p-4 text-sm sm:p-5 ${MUTED_TEXT_CLASS}`;

type CatalogSourcesSectionProps = {
  load: CatalogListLoad<CatalogSourceListItem>;
  now: number;
  pageNumber: number;
  includeArchived: boolean;
  syncingIds: ReadonlySet<string>;
  busyId: string | null;
  onIncludeArchivedChange: (includeArchived: boolean) => void;
  onRetry: () => void;
  onPreviousPage: () => void;
  onNextPage: () => void;
  onCreate: () => void;
  onEdit: (source: CatalogSource) => void;
  onArchiveToggle: (source: CatalogSource) => void;
  onSync: (source: CatalogSource) => void;
  onUpload: (source: CatalogSource) => void;
  onShowHistory: (source: CatalogSource) => void;
  onShowComparison: (source: CatalogSource) => void;
};

export function CatalogSourcesSection({
  load,
  now,
  pageNumber,
  includeArchived,
  syncingIds,
  busyId,
  onIncludeArchivedChange,
  onRetry,
  onPreviousPage,
  onNextPage,
  onCreate,
  onEdit,
  onArchiveToggle,
  onSync,
  onUpload,
  onShowHistory,
  onShowComparison,
}: CatalogSourcesSectionProps) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const view = catalogListView(load);
  const formatDate = (value: string | null) =>
    value ? formatUiDateTime(value, dateTimeFormat, { fallback: value }) : "—";

  return (
    <div id="settings-catalog-sources-section" className="space-y-4 text-sm">
      <section className={PANEL_CLASS}>
        <div className={PANEL_HEADER_CLASS}>
          <div className="min-w-0">
            <h2 className="text-[15px] font-semibold text-[var(--scry-ink2)]">
              {t("catalogSources.listTitle")}
            </h2>
            <p className={`mt-1 text-[12.5px] ${MUTED_TEXT_CLASS}`}>
              {t("catalogSources.listHelp")}
            </p>
          </div>
          <CheckboxField
            id="settings-catalog-sources-include-archived"
            label={t("catalogSources.showArchived")}
            checked={includeArchived}
            onCheckedChange={(checked) =>
              onIncludeArchivedChange(checked === true)
            }
            className="shrink-0"
          />
        </div>

        {view === "loading" ? (
          <p id="settings-catalog-sources-loading" className={STATE_TEXT_CLASS}>
            {t("label.loading")}
          </p>
        ) : view === "error" ? (
          <div
            id="settings-catalog-sources-error"
            role="alert"
            className="flex flex-col gap-3 p-4 text-sm text-[var(--scry-danger-text)] sm:flex-row sm:items-center sm:justify-between sm:p-5"
          >
            <span>{load.error}</span>
            <Button
              id="settings-catalog-sources-retry"
              type="button"
              variant="outline"
              size="sm"
              onClick={onRetry}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : view === "empty" ? (
          <p id="settings-catalog-sources-empty" className={STATE_TEXT_CLASS}>
            {pageNumber > 1
              ? t("catalogSources.emptyPage")
              : includeArchived
                ? t("catalogSources.emptyWithArchived")
                : t("catalogSources.empty")}
          </p>
        ) : (
          <Table
            role="table"
            overflow="clip"
            layout="fixed"
            density="dense"
            className="max-md:block"
          >
            <TableHeader role="rowgroup" className="max-md:sr-only">
              <TableRow className="border-[var(--scry-border3)] bg-[var(--scry-inset)] hover:bg-[var(--scry-inset)]">
                <TableHead
                  className={`w-[26%] font-semibold ${MUTED_TEXT_CLASS}`}
                >
                  {t("label.name")}
                </TableHead>
                <TableHead
                  className={`w-[22%] font-semibold ${MUTED_TEXT_CLASS}`}
                >
                  {t("catalogSources.columnOrigin")}
                </TableHead>
                <TableHead className={`font-semibold ${MUTED_TEXT_CLASS}`}>
                  {t("catalogSources.columnLastSync")}
                </TableHead>
                <TableActionsHead className="w-52">
                  {t("label.actions")}
                </TableActionsHead>
              </TableRow>
            </TableHeader>
            <TableBody role="rowgroup" className="max-md:block">
              {(load.page?.items ?? []).map((source) => {
                const archived = source.archivedAt !== null;
                const syncing = syncingIds.has(source.id);
                const busy = busyId === source.id;
                const summary =
                  source.origin === "URL"
                    ? accountSummary(source.accounts, now)
                    : null;
                return (
                  <TableRow
                    role="row"
                    data-ui="settings-table-row"
                    key={source.id}
                    id={selectorId("settings-catalog-source-row", source.id)}
                    className="border-[var(--scry-border3)] align-top hover:bg-[var(--scry-rowHover)] max-md:block max-md:py-2"
                  >
                    <TableCell role="cell" className="space-y-1 max-md:block">
                      <div className="font-medium break-words text-[var(--scry-ink2)] md:truncate">
                        {source.name}
                      </div>
                      <div className="flex flex-wrap gap-1">
                        {archived ? (
                          <Badge tone="neutral">
                            {t("catalogSources.archived")}
                          </Badge>
                        ) : (
                          <Badge tone="positive">
                            {t("catalogSources.active")}
                          </Badge>
                        )}
                        {syncing ? (
                          <Badge tone="info">
                            {t("catalogSources.syncing")}
                          </Badge>
                        ) : null}
                      </div>
                    </TableCell>
                    <TableCell
                      role="cell"
                      className={`space-y-1 max-md:block ${MUTED_TEXT_CLASS}`}
                    >
                      <div className="text-[var(--scry-ink2)]">
                        {source.origin === "URL"
                          ? t("catalogSources.originUrl")
                          : t("catalogSources.originUpload")}
                      </div>
                      {summary ? (
                        <div className="break-words">
                          {[
                            t("catalogSources.accounts.total", {
                              count: summary.total,
                            }),
                            t("catalogSources.accounts.activeCount", {
                              count: summary.active,
                            }),
                            t("catalogSources.accounts.inUse", {
                              used: summary.inUse,
                              capacity: summary.capacity,
                            }),
                          ]
                            .filter(Boolean)
                            .join(" · ")}
                        </div>
                      ) : null}
                      {summary && summary.expired > 0 ? (
                        <Badge tone="negative" className="whitespace-normal">
                          {t("catalogSources.accounts.expiredCount", {
                            count: summary.expired,
                          })}
                        </Badge>
                      ) : null}
                      {summary && summary.expiring > 0 ? (
                        <Badge tone="warning" className="whitespace-normal">
                          {t("catalogSources.accounts.expiringSoon")}
                        </Badge>
                      ) : null}
                      {source.origin === "URL" && !archived ? (
                        <div>
                          {source.enabled
                            ? t("catalogSources.scheduleEvery", {
                                hours: source.syncIntervalSeconds / 3600,
                              })
                            : t("catalogSources.scheduleOff")}
                        </div>
                      ) : null}
                    </TableCell>
                    <TableCell
                      role="cell"
                      className={`space-y-1 max-md:block ${MUTED_TEXT_CLASS}`}
                    >
                      {source.lastSyncOutcome === null ? (
                        <div>{t("catalogSources.neverSynced")}</div>
                      ) : (
                        <>
                          <div className="flex flex-wrap items-center gap-2">
                            {source.lastSyncOutcome === "ACTIVATED" ? (
                              <Badge tone="positive">
                                {t("catalogSources.outcomeActivated")}
                              </Badge>
                            ) : (
                              <Badge tone="negative">
                                {t("catalogSources.outcomeFailed")}
                              </Badge>
                            )}
                            <span>{formatDate(source.lastSyncAt)}</span>
                          </div>
                          {source.lastSyncOutcome === "ACTIVATED" &&
                          source.lastSyncGeneration !== null ? (
                            <>
                              <div className="text-[var(--scry-ink2)]">
                                {t("catalogSources.generation", {
                                  generation: source.lastSyncGeneration,
                                })}
                              </div>
                              <div>
                                {t("catalogSources.entryCounts", {
                                  accepted: source.lastSyncEntriesAccepted ?? 0,
                                  rejected: source.lastSyncEntriesRejected ?? 0,
                                })}
                              </div>
                            </>
                          ) : null}
                          {source.lastSyncOutcome === "FAILED" &&
                          source.lastSyncReason ? (
                            <div className="text-[var(--scry-danger-text)]">
                              {catalogSourceReasonText(
                                source.lastSyncReason,
                                t,
                              )}
                            </div>
                          ) : null}
                        </>
                      )}
                      {source.origin === "URL" &&
                      source.enabled &&
                      source.nextSyncAt ? (
                        <div>
                          {t("catalogSources.nextSync", {
                            date: formatDate(source.nextSyncAt),
                          })}
                        </div>
                      ) : null}
                    </TableCell>
                    <TableActionsCell
                      role="cell"
                      className="w-52 max-md:block max-md:w-full"
                    >
                      <div className="flex flex-wrap items-center justify-start gap-1 max-md:[&_button]:size-11 md:justify-center">
                        {archived ? null : source.origin === "URL" ? (
                          <IconButton
                            id={selectorId(
                              "settings-catalog-source-sync",
                              source.id,
                            )}
                            label={t("catalogSources.syncNow")}
                            tone="search"
                            onClick={() => onSync(source)}
                            disabled={syncing || busy}
                          >
                            <RefreshCw className="h-4 w-4" />
                          </IconButton>
                        ) : (
                          <IconButton
                            id={selectorId(
                              "settings-catalog-source-upload",
                              source.id,
                            )}
                            label={t("catalogSources.uploadList")}
                            tone="search"
                            onClick={() => onUpload(source)}
                            disabled={syncing || busy}
                          >
                            <Upload className="h-4 w-4" />
                          </IconButton>
                        )}
                        <IconButton
                          id={selectorId(
                            "settings-catalog-source-history",
                            source.id,
                          )}
                          label={t("catalogSources.history")}
                          tone="neutral"
                          onClick={() => onShowHistory(source)}
                        >
                          <History className="h-4 w-4" />
                        </IconButton>
                        {archived ? null : (
                          <IconButton
                            id={selectorId(
                              "settings-catalog-source-comparison",
                              source.id,
                            )}
                            label={t("catalogComparison.open")}
                            tone="neutral"
                            onClick={() => onShowComparison(source)}
                          >
                            <GitCompare className="h-4 w-4" />
                          </IconButton>
                        )}
                        {archived ? null : (
                          <IconButton
                            id={selectorId(
                              "settings-catalog-source-edit",
                              source.id,
                            )}
                            label={t("label.edit")}
                            tone="edit"
                            onClick={() => onEdit(source)}
                            disabled={busy}
                          >
                            <Edit className="h-4 w-4" />
                          </IconButton>
                        )}
                        <IconButton
                          id={selectorId(
                            archived
                              ? "settings-catalog-source-unarchive"
                              : "settings-catalog-source-archive",
                            source.id,
                          )}
                          label={
                            archived
                              ? t("catalogSources.unarchive")
                              : t("catalogSources.archive")
                          }
                          tone="neutral"
                          onClick={() => onArchiveToggle(source)}
                          disabled={busy}
                        >
                          {archived ? (
                            <ArchiveRestore className="h-4 w-4" />
                          ) : (
                            <Archive className="h-4 w-4" />
                          )}
                        </IconButton>
                      </div>
                    </TableActionsCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        )}

        {catalogPagerShown(view, pageNumber, load.page?.nextCursor ?? null) ? (
          <div
            id="settings-catalog-sources-pager"
            className="flex items-center justify-between gap-3 border-t border-border px-3 py-2"
          >
            <p className="text-[12.5px] text-[var(--scry-muted3)]">
              {t("catalogSources.pageNumber", { page: pageNumber })}
            </p>
            <div className="flex items-center gap-2">
              <Button
                id="settings-catalog-sources-previous-page"
                type="button"
                variant="secondary"
                size="sm"
                disabled={pageNumber <= 1 || load.loading}
                onClick={onPreviousPage}
              >
                {t("pendingImports.prev")}
              </Button>
              <Button
                id="settings-catalog-sources-next-page"
                type="button"
                variant="secondary"
                size="sm"
                disabled={!load.page?.nextCursor || load.loading}
                onClick={onNextPage}
              >
                {t("pendingImports.next")}
              </Button>
            </div>
          </div>
        ) : null}
      </section>

      <div className="flex justify-center">
        <AddNewButton
          id="settings-catalog-source-create"
          icon={Plus}
          label={t("catalogSources.create")}
          onClick={onCreate}
        />
      </div>
    </div>
  );
}
