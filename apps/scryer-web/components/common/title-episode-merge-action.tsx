import { useRef, useState } from "react";
import { Merge, TriangleAlert } from "lucide-react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { DecisionTag } from "@/components/common/decision-tag";
import {
  EpisodeMergeDirection,
  EpisodeMergePreviewList,
} from "@/components/common/episode-merge-preview";
import { LoadingMark } from "@/components/common/loading-mark";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import {
  applyEpisodeMergeMutation,
  episodeMergePreviewQuery,
  episodeMergesQuery,
  undoEpisodeMergeMutation,
} from "@/lib/graphql/episode-merge";
import { graphQlErrorExtension } from "@/lib/graphql/error-message";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  appendEpisodeMergePreview,
  buildEpisodeMergePreview,
  changedEpisodeMergePreviewReason,
  episodeMergeRefusalKey,
  episodeMergeErrorMessage,
  groupEpisodeMergeHistory,
  type EpisodeMergeHistoryPair,
  type EpisodeMergePreviewPage,
  type EpisodeMergeRecord,
} from "@/lib/utils/episode-merge";

const PAGE_SIZE = 50;

type UndoSelection =
  | { kind: "pair"; pair: EpisodeMergeHistoryPair }
  | { kind: "run"; runId: string; createdAt: string };

function MergeHistory({
  titleId,
  records,
  disabled,
  onUndo,
}: {
  titleId: string;
  records: EpisodeMergeRecord[];
  disabled: boolean;
  onUndo: (target: UndoSelection) => void;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const runs = groupEpisodeMergeHistory(records);
  if (runs.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">{t("history.empty")}</p>
    );
  }
  return (
    <ol className="space-y-2">
      {runs.map((run) => (
        <li key={run.runId} className="min-w-0 rounded-lg border border-border">
          <div className="flex flex-wrap items-center justify-between gap-2 p-3">
            <h3 className="flex min-w-0 flex-wrap items-center gap-x-2 text-sm font-medium">
              <time
                id={`episode-merge-${titleId}-run-${run.runId}`}
                dateTime={run.createdAt}
              >
                {formatUiDateTime(run.createdAt, dateTimeFormat)}
              </time>
              {run.origin === "AUTOMATIC" ? (
                <DecisionTag
                  label={t("settings.backupsAutomatic")}
                  symbol="bolt"
                  tone="info"
                />
              ) : (
                <DecisionTag
                  label={t("settings.backupsManual")}
                  symbol="pencil"
                />
              )}
            </h3>
            {run.canUndo ? (
              <Button
                id={`episode-merge-${titleId}-undo-run-${run.runId}`}
                type="button"
                variant="outline"
                size="sm"
                disabled={disabled}
                aria-describedby={`episode-merge-${titleId}-run-${run.runId}`}
                className="h-auto min-h-8 max-w-full whitespace-normal"
                onClick={() =>
                  onUndo({
                    kind: "run",
                    runId: run.runId,
                    createdAt: run.createdAt,
                  })
                }
              >
                {t("episodeMerge.undoRun")}
              </Button>
            ) : null}
          </div>
          <ul>
            {run.pairs.map((pair) => (
              <li
                key={pair.id}
                className="flex flex-wrap items-center justify-between gap-2 border-t border-border px-3 py-2"
              >
                <EpisodeMergeDirection
                  id={`episode-merge-${titleId}-pair-${pair.id}`}
                  before={pair.before}
                  after={pair.after}
                />
                {pair.undoneAt ? (
                  <DecisionTag label={t("episodeMerge.undone")} symbol="dash" />
                ) : (
                  <Button
                    id={`episode-merge-${titleId}-undo-pair-${pair.id}`}
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={disabled}
                    aria-describedby={`episode-merge-${titleId}-pair-${pair.id}`}
                    className="h-auto min-h-8 max-w-full whitespace-normal"
                    onClick={() => onUndo({ kind: "pair", pair })}
                  >
                    {t("episodeMerge.undoPair")}
                  </Button>
                )}
              </li>
            ))}
          </ul>
        </li>
      ))}
    </ol>
  );
}

export function TitleEpisodeMergeAction({
  titleId,
  onTitleChanged,
}: {
  titleId: string;
  onTitleChanged?: () => Promise<void>;
}) {
  const t = useTranslate();
  const dateTimeFormat = useUiDateTimeFormat();
  const client = useClient();
  const setGlobalStatus = useGlobalStatus();
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState<"preview" | "history">("preview");
  const [previewPage, setPreviewPage] =
    useState<EpisodeMergePreviewPage | null>(null);
  const [previewOffset, setPreviewOffset] = useState(0);
  const [previewIssue, setPreviewIssue] = useState("");
  const [previewChangeKey, setPreviewChangeKey] = useState<string | null>(null);
  const [loadingPreview, setLoadingPreview] = useState(false);
  const [history, setHistory] = useState<{
    records: EpisodeMergeRecord[];
    nextOffset: number | null;
  } | null>(null);
  const [historyIssue, setHistoryIssue] = useState("");
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [undoTarget, setUndoTarget] = useState<UndoSelection | null>(null);
  const [undoIssue, setUndoIssue] = useState<{
    message: string;
    refused: boolean;
  } | null>(null);
  const [result, setResult] = useState("");
  const [saving, setSaving] = useState(false);
  const generation = useRef(0);
  const historyTab = useRef<HTMLButtonElement>(null);
  const preview = previewPage && buildEpisodeMergePreview(previewPage);
  const busy = saving || loadingHistory || loadingPreview;

  const loadPreview = async ({
    offset = 0,
    current = null,
  }: { offset?: number; current?: EpisodeMergePreviewPage | null } = {}) => {
    const request = generation.current;
    setLoadingPreview(true);
    setPreviewIssue("");
    try {
      const readPage = async (pageOffset: number) => {
        const { data, error } = await client
          .query<{ episodeMergePreview: EpisodeMergePreviewPage }>(
            episodeMergePreviewQuery,
            { input: { titleId, limit: PAGE_SIZE, offset: pageOffset } },
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (error) throw error;
        return data?.episodeMergePreview;
      };

      const page = await readPage(offset);
      if (request !== generation.current) return;
      if (!page) {
        setPreviewIssue(t("status.failedToLoad"));
        return;
      }
      const next = current ? appendEpisodeMergePreview(current, page) : page;
      if (next) {
        setPreviewPage(next);
        setPreviewOffset(offset + PAGE_SIZE);
      } else {
        setPreviewChangeKey("episodeMerge.refusal.previewStale");
        setPreviewPage(null);
        const first = await readPage(0);
        if (request !== generation.current) return;
        setPreviewPage(first ?? null);
        setPreviewOffset(PAGE_SIZE);
        if (!first) setPreviewIssue(t("status.failedToLoad"));
      }
    } catch (error) {
      if (request === generation.current) {
        setPreviewIssue(
          episodeMergeErrorMessage(error, t, t("status.failedToLoad")),
        );
      }
    } finally {
      if (request === generation.current) setLoadingPreview(false);
    }
  };

  const loadHistory = async (offset = 0) => {
    const request = generation.current;
    setLoadingHistory(true);
    setHistoryIssue("");
    if (offset === 0) setHistory(null);
    try {
      const { data, error } = await client
        .query<{ episodeMerges: EpisodeMergeRecord[] }>(
          episodeMergesQuery,
          { titleId, limit: PAGE_SIZE, offset },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (error) throw error;
      if (request !== generation.current) return;
      const records = data?.episodeMerges;
      if (!records) {
        setHistoryIssue(t("status.failedToLoad"));
        return;
      }
      setHistory((current) => ({
        records:
          offset === 0 ? records : [...(current?.records ?? []), ...records],
        nextOffset: records.length === PAGE_SIZE ? offset + PAGE_SIZE : null,
      }));
    } catch (error) {
      if (request === generation.current) {
        setHistoryIssue(
          episodeMergeErrorMessage(error, t, t("status.failedToLoad")),
        );
      }
    } finally {
      if (request === generation.current) setLoadingHistory(false);
    }
  };

  const refreshTitle = async () => {
    try {
      await onTitleChanged?.();
    } catch (error) {
      setGlobalStatus(
        episodeMergeErrorMessage(error, t, t("status.failedToLoad")),
        {
          level: "ERROR",
        },
      );
    }
  };

  const handleOpenChange = (nextOpen: boolean) => {
    if (saving) return;
    setOpen(nextOpen);
    if (nextOpen) {
      void loadPreview();
    } else {
      generation.current += 1;
      setTab("preview");
      setPreviewPage(null);
      setPreviewIssue("");
      setPreviewChangeKey(null);
      setLoadingPreview(false);
      setHistory(null);
      setHistoryIssue("");
      setLoadingHistory(false);
      setUndoTarget(null);
      setUndoIssue(null);
      setResult("");
    }
  };

  const apply = async () => {
    if (busy || !previewPage?.fingerprint || previewPage.pairsToMerge === 0)
      return;
    setSaving(true);
    setPreviewChangeKey(null);
    setResult("");
    setPreviewIssue("");
    try {
      const { data, error } = await client
        .mutation<{ applyEpisodeMerge: { pairsMerged: number } }>(
          applyEpisodeMergeMutation,
          { input: { titleId, fingerprint: previewPage.fingerprint } },
        )
        .toPromise();
      if (error) throw error;
      const applied = data?.applyEpisodeMerge;
      if (!applied) {
        setPreviewIssue(t("status.failedToUpdate"));
        return;
      }
      setPreviewPage(null);
      setResult(t("episodeMerge.applied", { count: applied.pairsMerged }));
      setTab("history");
      historyTab.current?.focus();
      await Promise.all([loadHistory(), refreshTitle()]);
    } catch (error) {
      const changed = changedEpisodeMergePreviewReason(error);
      if (changed) {
        setPreviewChangeKey(episodeMergeRefusalKey(changed));
        setPreviewPage(null);
        await loadPreview();
      } else {
        setPreviewIssue(
          episodeMergeErrorMessage(error, t, t("status.failedToUpdate")),
        );
      }
    } finally {
      setSaving(false);
    }
  };

  const undo = async () => {
    if (busy || !undoTarget) return;
    setSaving(true);
    setUndoIssue(null);
    setResult("");
    try {
      const target =
        undoTarget.kind === "pair"
          ? { mergeId: undoTarget.pair.id }
          : { runId: undoTarget.runId };
      const { data, error } = await client
        .mutation<{ undoEpisodeMerge: { pairsUndone: number } }>(
          undoEpisodeMergeMutation,
          { input: { titleId, ...target } },
        )
        .toPromise();
      if (error) throw error;
      const undone = data?.undoEpisodeMerge;
      if (!undone) {
        setUndoIssue({ message: t("status.failedToUpdate"), refused: false });
        return;
      }
      setUndoTarget(null);
      setPreviewPage(null);
      setPreviewIssue("");
      setPreviewChangeKey(null);
      setResult(t("episodeMerge.restored", { count: undone.pairsUndone }));
      await Promise.all([loadHistory(), refreshTitle()]);
      historyTab.current?.focus();
    } catch (error) {
      setUndoIssue({
        message: episodeMergeErrorMessage(error, t, t("status.failedToUpdate")),
        refused:
          graphQlErrorExtension(error, "VALIDATION_ERROR", "reason") !== null,
      });
    } finally {
      setSaving(false);
    }
  };

  const undoLabel =
    undoTarget?.kind === "run"
      ? t("episodeMerge.undoRun")
      : t("episodeMerge.undoPair");

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      <DialogTrigger asChild>
        <Button
          id={`episode-merge-${titleId}`}
          type="button"
          size="sm"
          variant="outline"
          className="h-auto min-h-8 max-w-full whitespace-normal"
        >
          <Merge aria-hidden />
          <span>{t("episodeMerge.action")}</span>
        </Button>
      </DialogTrigger>
      <DialogContent
        showCloseButton={!saving}
        className="flex max-h-[calc(100dvh-2rem)] min-w-0 flex-col overflow-hidden p-4 sm:max-w-3xl sm:p-6"
      >
        <DialogHeader className="shrink-0 pe-6 text-start">
          <DialogTitle>{t("episodeMerge.action")}</DialogTitle>
          <DialogDescription>
            {t("episodeMerge.noFilesDeleted")}
          </DialogDescription>
        </DialogHeader>
        {saving && tab === "preview" && !loadingPreview ? (
          <p role="status" className="sr-only">
            {t("label.loading")}
          </p>
        ) : null}
        {result ? (
          <p role="status" className="shrink-0 text-sm">
            {result}
          </p>
        ) : null}
        <Tabs
          value={tab}
          activationMode="manual"
          className="flex min-h-0 flex-col"
          onValueChange={(value) => {
            if (saving) return;
            if (value === "history") {
              setTab("history");
              if (!history && !loadingHistory) void loadHistory();
            } else {
              setTab("preview");
              if (!previewPage && !loadingPreview) void loadPreview();
            }
          }}
        >
          <TabsList
            aria-label={t("episodeMerge.action")}
            className="w-fit shrink-0"
          >
            <TabsTrigger value="preview">
              {t("lists.preview.heading")}
            </TabsTrigger>
            <TabsTrigger value="history" ref={historyTab}>
              {t("activity.history")}
            </TabsTrigger>
          </TabsList>

          <TabsContent
            value="preview"
            className="min-h-0 space-y-3 overflow-y-auto rounded-md p-1 focus-visible:ring-1 focus-visible:ring-[var(--scry-accent-ring)] focus-visible:ring-inset"
          >
            {previewChangeKey ? (
              <p
                role="alert"
                className="flex items-start gap-2 text-sm text-[var(--scry-warning-text)]"
              >
                <TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden />
                {t(previewChangeKey)}
              </p>
            ) : null}
            {previewIssue ? (
              <p role="alert" className="text-sm text-destructive">
                {previewIssue}
              </p>
            ) : null}
            {preview ? <EpisodeMergePreviewList preview={preview} /> : null}
            {loadingPreview ? (
              <p
                role="status"
                className="flex items-center gap-2 text-sm text-muted-foreground"
              >
                <LoadingMark className="size-4" />
                {t("label.loading")}
              </p>
            ) : null}
            {preview?.hasMore || (!preview && previewIssue) ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={saving || loadingPreview}
                onClick={() =>
                  void loadPreview(
                    previewPage
                      ? { offset: previewOffset, current: previewPage }
                      : {},
                  )
                }
              >
                {t(previewIssue ? "label.retry" : "label.loadMore")}
              </Button>
            ) : null}
          </TabsContent>

          <TabsContent
            value="history"
            className="min-h-0 space-y-3 overflow-y-auto rounded-md p-1 focus-visible:ring-1 focus-visible:ring-[var(--scry-accent-ring)] focus-visible:ring-inset"
          >
            {historyIssue ? (
              <p role="alert" className="text-sm text-destructive">
                {historyIssue}
              </p>
            ) : null}
            {history ? (
              <MergeHistory
                titleId={titleId}
                records={history.records}
                disabled={busy}
                onUndo={(target) => {
                  setUndoIssue(null);
                  setUndoTarget(target);
                }}
              />
            ) : null}
            {loadingHistory ? (
              <p
                role="status"
                className="flex items-center gap-2 text-sm text-muted-foreground"
              >
                <LoadingMark className="size-4" />
                {t("label.loading")}
              </p>
            ) : null}
            {history?.nextOffset != null || historyIssue ? (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={saving || loadingHistory}
                onClick={() => void loadHistory(history?.nextOffset ?? 0)}
              >
                {t(historyIssue ? "label.retry" : "label.loadMore")}
              </Button>
            ) : null}
          </TabsContent>
        </Tabs>

        <DialogFooter className="shrink-0">
          <DialogClose asChild>
            <Button type="button" variant="outline" disabled={saving}>
              {t("label.close")}
            </Button>
          </DialogClose>
          {tab === "preview" && preview && preview.pairsToMerge > 0 ? (
            <Button
              type="button"
              variant="primary"
              className="h-auto min-h-9 whitespace-normal"
              disabled={busy}
              onClick={() => void apply()}
            >
              {saving ? <LoadingMark className="size-4" /> : null}
              {t("episodeMerge.confirm", { count: preview.pairsToMerge })}
            </Button>
          ) : null}
        </DialogFooter>

        <ConfirmDialog
          open={undoTarget !== null}
          title={undoLabel}
          description={t("episodeMerge.undoHelp")}
          confirmLabel={t("catalogComparison.undo")}
          confirmButtonVariant="primary"
          cancelLabel={t("label.cancel")}
          isBusy={saving}
          onCancel={() => {
            if (!saving) setUndoTarget(null);
          }}
          onConfirm={undo}
        >
          {undoTarget?.kind === "pair" ? (
            <EpisodeMergeDirection
              before={undoTarget.pair.before}
              after={undoTarget.pair.after}
            />
          ) : undoTarget ? (
            <p className="text-sm font-medium tabular-nums">
              {formatUiDateTime(undoTarget.createdAt, dateTimeFormat)}
            </p>
          ) : null}
          {undoIssue ? (
            <div
              role="alert"
              className="mt-2 space-y-1 text-sm text-destructive"
            >
              {undoIssue.refused ? (
                <p className="font-medium">{t("episodeMerge.undoFailed")}</p>
              ) : null}
              <p>{undoIssue.message}</p>
            </div>
          ) : null}
          {saving ? (
            <p
              role="status"
              className="mt-2 flex items-center gap-2 text-sm text-muted-foreground"
            >
              <LoadingMark className="size-4" />
              {t("label.loading")}
            </p>
          ) : null}
        </ConfirmDialog>
      </DialogContent>
    </Dialog>
  );
}
