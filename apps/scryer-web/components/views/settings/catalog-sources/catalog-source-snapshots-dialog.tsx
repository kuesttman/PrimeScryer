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
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { useCatalogSourceSnapshots } from "@/lib/hooks/use-catalog-source-snapshots";
import { catalogSourceReasonText } from "@/lib/utils/catalog-source-error-message";
import {
  type CatalogSnapshotStatus,
  type CatalogSource,
  type CatalogSyncTrigger,
  catalogListView,
  catalogPagerShown,
} from "@/lib/utils/catalog-sources";
import { formatUiDateTime } from "@/lib/utils/date-format";
import { selectorId } from "@/lib/utils/dom-ids";

const MUTED_TEXT_CLASS = "text-[var(--scry-muted3)]";

const STATUS_TONE: Record<
  CatalogSnapshotStatus,
  "info" | "positive" | "neutral" | "negative"
> = {
  BUILDING: "info",
  ACTIVE: "positive",
  SUPERSEDED: "neutral",
  FAILED: "negative",
};

const STATUS_KEY: Record<CatalogSnapshotStatus, string> = {
  BUILDING: "catalogSources.snapshotBuilding",
  ACTIVE: "catalogSources.snapshotActive",
  SUPERSEDED: "catalogSources.snapshotSuperseded",
  FAILED: "catalogSources.snapshotFailed",
};

const TRIGGER_KEY: Record<CatalogSyncTrigger, string> = {
  SCHEDULE: "catalogSources.triggerSchedule",
  MANUAL: "catalogSources.triggerManual",
  UPLOAD: "catalogSources.triggerUpload",
};

type CatalogSourceSnapshotsDialogProps = {
  /** The source whose history is open, or null when the dialog is closed. */
  source: CatalogSource | null;
  /** Moves on when a sync of the source ends, to read the page again. */
  refreshVersion: number;
  onClose: () => void;
};

export function CatalogSourceSnapshotsDialog({
  source,
  refreshVersion,
  onClose,
}: CatalogSourceSnapshotsDialogProps) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const { load, pageNumber, goNext, goPrevious, restart } =
    useCatalogSourceSnapshots(source?.id ?? null, refreshVersion);
  const view = catalogListView(load);

  return (
    <Dialog
      open={source !== null}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        id="settings-catalog-source-history"
        className="max-h-[85vh] overflow-y-auto sm:max-w-4xl"
      >
        <DialogHeader>
          <DialogTitle>
            {t("catalogSources.historyTitle", { name: source?.name ?? "" })}
          </DialogTitle>
          <DialogDescription>
            {t("catalogSources.historyHelp")}
          </DialogDescription>
        </DialogHeader>

        {view === "loading" ? (
          <p className={`text-sm ${MUTED_TEXT_CLASS}`}>{t("label.loading")}</p>
        ) : view === "error" ? (
          <div
            role="alert"
            className="flex flex-col gap-3 text-sm text-[var(--scry-danger-text)] sm:flex-row sm:items-center sm:justify-between"
          >
            <span>{load.error}</span>
            <Button
              id="settings-catalog-source-history-retry"
              type="button"
              variant="outline"
              size="sm"
              onClick={restart}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : view === "empty" ? (
          <p className={`text-sm ${MUTED_TEXT_CLASS}`}>
            {pageNumber > 1
              ? t("catalogSources.historyEmptyPage")
              : t("catalogSources.historyEmpty")}
          </p>
        ) : (
          <Table overflow="clip" layout="fixed" density="dense">
            <TableHeader>
              <TableRow className="border-[var(--scry-border3)] bg-[var(--scry-inset)] hover:bg-[var(--scry-inset)]">
                <TableHead className={`w-20 font-semibold ${MUTED_TEXT_CLASS}`}>
                  {t("catalogSources.columnGeneration")}
                </TableHead>
                <TableHead className={`font-semibold ${MUTED_TEXT_CLASS}`}>
                  {t("catalogSources.columnStarted")}
                </TableHead>
                <TableHead
                  className={`w-[22%] font-semibold ${MUTED_TEXT_CLASS}`}
                >
                  {t("label.status")}
                </TableHead>
                <TableHead
                  className={`w-[30%] font-semibold ${MUTED_TEXT_CLASS}`}
                >
                  {t("catalogSources.columnEntries")}
                </TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {(load.page?.items ?? []).map((snapshot) => (
                <TableRow
                  key={snapshot.id}
                  id={selectorId("settings-catalog-snapshot-row", snapshot.id)}
                  className="border-[var(--scry-border3)] align-top"
                >
                  <TableCell className="tabular-nums text-[var(--scry-ink2)]">
                    {snapshot.generation}
                  </TableCell>
                  <TableCell className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
                    <div className="text-[var(--scry-ink2)]">
                      {formatUiDateTime(snapshot.startedAt, dateTimeFormat, {
                        fallback: snapshot.startedAt,
                      })}
                    </div>
                    <div>{t(TRIGGER_KEY[snapshot.trigger])}</div>
                  </TableCell>
                  <TableCell className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
                    <Badge tone={STATUS_TONE[snapshot.status]}>
                      {t(STATUS_KEY[snapshot.status])}
                    </Badge>
                    {snapshot.status === "FAILED" && snapshot.failureReason ? (
                      <div className="text-[var(--scry-danger-text)]">
                        {catalogSourceReasonText(snapshot.failureReason, t)}
                      </div>
                    ) : null}
                  </TableCell>
                  <TableCell className={`space-y-1 ${MUTED_TEXT_CLASS}`}>
                    <div>
                      {t("catalogSources.entryCounts", {
                        accepted: snapshot.entriesAccepted,
                        rejected: snapshot.entriesRejected,
                      })}
                    </div>
                    <div>
                      {t("catalogSources.entriesReadDuplicates", {
                        read: snapshot.entriesRead,
                        duplicates: snapshot.duplicateEntries,
                      })}
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}

        {catalogPagerShown(view, pageNumber, load.page?.nextCursor ?? null) ? (
          <div className="flex items-center justify-between gap-3">
            <p className={`text-[12.5px] ${MUTED_TEXT_CLASS}`}>
              {t("catalogSources.pageNumber", { page: pageNumber })}
            </p>
            <div className="flex items-center gap-2">
              <Button
                id="settings-catalog-source-history-previous-page"
                type="button"
                variant="secondary"
                size="sm"
                disabled={pageNumber <= 1 || load.loading}
                onClick={goPrevious}
              >
                {t("pendingImports.prev")}
              </Button>
              <Button
                id="settings-catalog-source-history-next-page"
                type="button"
                variant="secondary"
                size="sm"
                disabled={!load.page?.nextCursor || load.loading}
                onClick={goNext}
              >
                {t("pendingImports.next")}
              </Button>
            </div>
          </div>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
