import { useEffect, useRef, useState } from "react";
import { Info, Plus } from "lucide-react";
import { useClient, useQuery } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import { SourceList } from "@/components/views/settings/source-list";
import { SourceProgramDialog } from "@/components/views/settings/source-program-dialog";
import { useTranslate } from "@/lib/context/translate-context";
import {
  createSourceProgramMutation,
  deleteSourceProgramMutation,
  moveListedSourceMutation,
  sourceListQuery,
  updateSourceProgramMutation,
  type ListedSource,
  type SourceList as SourceListData,
  type SourceProgramInput,
} from "@/lib/graphql/source-list";
import { documentHidden } from "@/lib/utils/catalog-page-refresher";
import {
  isListedSourceGone,
  listedSourceName,
  sourceListErrorMessage,
} from "@/lib/utils/source-list";

/** Most rows of one kind the server lists. */
const LISTED_PER_KIND = 200;

type ProgramDialog =
  { kind: "create" } | { kind: "edit" | "remove"; source: ListedSource };

/** Every source on one list, in the owner's order. */
export function SettingsSourceListContainer({
  canManageCatalogSettings,
}: {
  canManageCatalogSettings: boolean;
}) {
  const t = useTranslate();
  const client = useClient();
  const [visible, setVisible] = useState(() => !documentHidden());
  const [dialog, setDialog] = useState<ProgramDialog | null>(null);
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<string | null>(null);
  const mutating = useRef(false);
  const listFocus = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onVisibility = () => setVisible(!documentHidden());
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, []);

  const [{ data, error, fetching, stale }, runQuery] = useQuery<{
    unifiedAcquisitionSources: SourceListData;
  }>({
    query: sourceListQuery,
    pause: !visible,
    requestPolicy: "network-only",
  });
  const sources = data?.unifiedAcquisitionSources.nodes;
  const loading = fetching || stale || !visible;
  // A hidden tab reads the list again when it comes back.
  const reload = () => {
    if (!documentHidden()) runQuery({ requestPolicy: "network-only" });
  };
  const disabled = busy || loading || !!error;

  function openDialog(next: ProgramDialog | null) {
    setActionError(null);
    setAnnouncement(null);
    setDialog(next);
  }

  async function mutate(
    query: string,
    variables: Record<string, unknown>,
    announce: string,
  ): Promise<void> {
    if (mutating.current || documentHidden()) return;
    mutating.current = true;
    setBusy(true);
    setActionError(null);
    setAnnouncement(null);
    try {
      const result = await client
        .mutation<Record<string, unknown>>(query, variables)
        .toPromise();
      if (result.error) throw result.error;
      setDialog(null);
      setAnnouncement(announce);
      reload();
    } catch (cause) {
      setActionError(
        sourceListErrorMessage(cause, t("acquisitionSources.saveError"), t),
      );
      if (isListedSourceGone(cause)) reload();
    } finally {
      mutating.current = false;
      setBusy(false);
    }
  }

  function move(source: ListedSource, targetId: string) {
    const target = sources?.findIndex(({ id }) => id === targetId) ?? -1;
    if (disabled || target < 0 || source.id === targetId) return;
    void mutate(
      moveListedSourceMutation,
      { id: source.id, targetId },
      t("acquisitionSources.moved", {
        name: listedSourceName(source, t),
        position: target + 1,
      }),
    );
  }

  function save(input: SourceProgramInput) {
    const saved = t("acquisitionSources.saved");
    if (dialog?.kind === "edit")
      void mutate(
        updateSourceProgramMutation,
        { id: dialog.source.id, input },
        saved,
      );
    else void mutate(createSourceProgramMutation, { input }, saved);
  }

  return (
    <section
      aria-label={t("sourceList.all")}
      className="@container min-w-0 space-y-4"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <p className="flex min-w-0 max-w-prose items-start gap-2 text-sm text-muted-foreground">
          <Info className="mt-0.5 size-4 shrink-0" aria-hidden="true" />
          <span>{t("sourceList.orderNote")}</span>
        </p>
        <Button
          type="button"
          className="h-auto min-h-9 whitespace-normal aria-disabled:opacity-50 max-sm:min-h-11"
          aria-disabled={disabled}
          onClick={() => {
            if (!disabled) openDialog({ kind: "create" });
          }}
        >
          <Plus aria-hidden="true" />
          {t("sourceList.addProgram")}
        </Button>
      </div>
      {!canManageCatalogSettings && (
        <p className="text-xs text-muted-foreground">
          {t("sourceList.hiddenKinds")}
        </p>
      )}
      {/* The list itself shows the change. A visible line would push the row
          away from the pointer between two moves. */}
      <p role="status" className="sr-only">
        {announcement}
      </p>
      {!dialog && actionError && (
        <p role="alert" className="text-sm text-destructive wrap-anywhere">
          {actionError}
        </p>
      )}
      <div
        ref={listFocus}
        tabIndex={-1}
        role="group"
        aria-label={t("sourceList.all")}
        className="space-y-3 rounded-md"
      >
        {error ? (
          <div className="flex flex-wrap items-center gap-2">
            <p role="alert" className="text-sm text-destructive wrap-anywhere">
              {sourceListErrorMessage(
                error,
                t("acquisitionSources.loadError"),
                t,
              )}
            </p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="max-sm:min-h-11"
              disabled={loading}
              onClick={reload}
            >
              {t("label.retry")}
            </Button>
          </div>
        ) : sources?.length ? (
          <SourceList
            sources={sources}
            busy={disabled}
            onMove={move}
            onEditProgram={(source) => openDialog({ kind: "edit", source })}
          />
        ) : (
          <p
            role="status"
            className="rounded-lg border border-dashed px-4 py-6 text-sm text-muted-foreground"
          >
            {t(sources ? "sourceList.empty" : "label.loading")}
          </p>
        )}
        {data?.unifiedAcquisitionSources.truncated && (
          <p className="text-xs text-muted-foreground">
            {t("sourceList.truncated", { limit: LISTED_PER_KIND })}
          </p>
        )}
      </div>

      {(dialog?.kind === "create" || dialog?.kind === "edit") && (
        <SourceProgramDialog
          key={dialog.kind === "edit" ? dialog.source.id : "create"}
          source={dialog.kind === "edit" ? dialog.source : null}
          busy={busy}
          error={actionError}
          onClose={() => openDialog(null)}
          onCloseAutoFocus={() => {}}
          onSave={save}
          onRemove={() => {
            if (dialog.kind === "edit")
              openDialog({ kind: "remove", source: dialog.source });
          }}
        />
      )}
      {dialog?.kind === "remove" && (
        <ConfirmDialog
          open
          title={t("sourceList.removeProgram")}
          description={t("sourceList.removeProgramConfirm", {
            name: listedSourceName(dialog.source, t),
          })}
          cancelLabel={t("label.cancel")}
          confirmLabel={t("label.remove")}
          isBusy={busy}
          onCloseAutoFocus={(event) => {
            // The row or the dialog that opened this one is gone.
            event.preventDefault();
            listFocus.current?.focus();
          }}
          onCancel={() => {
            if (!busy) openDialog(null);
          }}
          onConfirm={() =>
            mutate(
              deleteSourceProgramMutation,
              { id: dialog.source.id },
              t("sourceList.programRemoved"),
            )
          }
        >
          {actionError && (
            <p role="alert" className="text-sm text-destructive wrap-anywhere">
              {actionError}
            </p>
          )}
        </ConfirmDialog>
      )}
    </section>
  );
}
