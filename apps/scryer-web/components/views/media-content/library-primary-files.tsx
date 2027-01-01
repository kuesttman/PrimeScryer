import { useRef, useState } from "react";
import { Link } from "react-router";
import { useClient } from "urql";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { useJobRunToasts } from "@/components/root/job-run-provider";
import { Button } from "@/components/ui/button";
import { useTranslate } from "@/lib/context/translate-context";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import { selectLibraryPrimaryFilesMutation } from "@/lib/graphql/mutations";
import { previewLibraryPrimaryFilesQuery } from "@/lib/graphql/queries";
import { normalizeJobRun } from "@/lib/utils/job-runs";

type PreviewPage = {
  items: {
    titleName: string;
    previousPath: string | null;
    selectedPath: string;
  }[];
  nextCursor: string | null;
};

// Keep only the cursors needed to page back. Each step pushes or pops one.
type Cursor = { after: string; previous: Cursor | null };

export function LibraryPrimaryFiles({
  libraryId,
  libraryName,
  disabled,
}: {
  libraryId: string;
  libraryName: string;
  disabled: boolean;
}) {
  const t = useTranslate();
  const client = useClient();
  const { registerInteractiveJobRun } = useJobRunToasts();
  const [open, setOpen] = useState(false);
  const [reading, setReading] = useState(false);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [page, setPage] = useState<PreviewPage | null>(null);
  const [cursor, setCursor] = useState<Cursor | null>(null);
  const [started, setStarted] = useState(false);
  const requestId = useRef(0);

  async function preview(target: Cursor | null, first = false) {
    const id = ++requestId.current;
    if (first) {
      setPage(null);
      setCursor(null);
      setOpen(true);
    }
    setError(null);
    setReading(true);
    try {
      const { data, error } = await client
        .query<{ previewLibraryPrimaryFiles: PreviewPage }>(
          previewLibraryPrimaryFilesQuery,
          { libraryId, after: target?.after ?? null },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (id !== requestId.current) return;
      if (error) throw error;
      const result = data?.previewLibraryPrimaryFiles;
      if (!result) throw new Error(t("status.apiError"));
      setCursor(target);
      setPage(result);
    } catch (error) {
      if (id === requestId.current) {
        setError(
          userFacingGraphQlErrorMessage(error, t("status.failedToLoad"), t),
        );
      }
    } finally {
      if (id === requestId.current) setReading(false);
    }
  }

  async function start() {
    setStarting(true);
    try {
      const { data, error } = await client
        .mutation<{ selectLibraryPrimaryFiles: unknown }>(
          selectLibraryPrimaryFilesMutation,
          { libraryId },
        )
        .toPromise();
      if (error) throw error;
      const run = normalizeJobRun(data?.selectLibraryPrimaryFiles);
      if (!run) throw new Error(t("status.apiError"));
      registerInteractiveJobRun(run);
      setStarted(true);
      setOpen(false);
    } catch (error) {
      setError(userFacingGraphQlErrorMessage(error, t("status.apiError"), t));
    } finally {
      setStarting(false);
    }
  }

  const next = page?.nextCursor;
  return (
    <div className="space-y-3">
      <p className="text-xs text-muted-foreground">
        {t("jobs.builtin.LibraryPrimaryFiles.description")}
      </p>
      <div className="flex flex-wrap items-center gap-3">
        <Button
          type="button"
          variant="outline"
          disabled={disabled || starting}
          onClick={() => void preview(null, true)}
        >
          {t("rootChange.preview")}
        </Button>
        {started ? (
          <Link
            className="text-sm text-[var(--scry-accent-text)] underline"
            to="/activity"
          >
            {t("nav.activity")} · {t("activity.running.title")}
          </Link>
        ) : null}
      </div>
      <ConfirmDialog
        open={open}
        title={`${t("jobs.builtin.LibraryPrimaryFiles.name")} · ${libraryName}`}
        description={t("jobs.builtin.LibraryPrimaryFiles.description")}
        contentClassName="max-w-2xl"
        confirmLabel={t("rootChange.confirm")}
        confirmButtonVariant="primary"
        confirmDisabled={
          disabled ||
          reading ||
          !!error ||
          !page ||
          (!cursor && !next && !page.items.length)
        }
        isBusy={starting}
        cancelLabel={t("label.cancel")}
        onCancel={() => {
          if (starting) return;
          requestId.current++;
          setOpen(false);
        }}
        onConfirm={start}
      >
        <div className="space-y-3 text-sm" aria-live="polite">
          {error ? (
            <p role="alert" className="text-destructive">
              {error}
            </p>
          ) : null}
          {reading ? (
            <p>{t("label.loading")}</p>
          ) : page ? (
            <>
              <p>
                {t("settings.primaryChanges", { count: page.items.length })}
              </p>
              {next ? <p>{t("settings.primaryMore")}</p> : null}
              <ol className="divide-y divide-border">
                {page.items.map((item, index) => (
                  <li key={index} className="space-y-1 break-all py-2">
                    <strong>{item.titleName}</strong>
                    <p className="text-xs text-muted-foreground">
                      {item.previousPath ?? t("label.none")}
                    </p>
                    <p className="text-xs">→ {item.selectedPath}</p>
                  </li>
                ))}
              </ol>
              {next || cursor ? (
                <div className="flex flex-wrap gap-2">
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={starting || !cursor}
                    onClick={() => cursor && void preview(cursor.previous)}
                  >
                    {t("mediaIssue.previousPage")}
                  </Button>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={starting || !next}
                    onClick={() =>
                      next && void preview({ after: next, previous: cursor })
                    }
                  >
                    {t("mediaIssue.nextPage")}
                  </Button>
                </div>
              ) : null}
            </>
          ) : null}
        </div>
      </ConfirmDialog>
    </div>
  );
}
