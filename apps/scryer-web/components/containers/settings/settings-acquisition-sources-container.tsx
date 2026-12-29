import { useEffect, useRef, useState } from "react";
import { Link2, Plus } from "lucide-react";
import { useClient, useQuery } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import {
  AcquisitionSourceEditor,
  LinkAcquisitionSourceDialog,
} from "@/components/views/settings/acquisition-source-dialogs";
import { AcquisitionSourcesList } from "@/components/views/settings/acquisition-sources-list";
import { useTranslate } from "@/lib/context/translate-context";
import {
  acquisitionSourceClientsQuery,
  acquisitionSourcesQuery,
  createAcquisitionSourceMutation,
  linkAcquisitionSourceMutation,
  reorderAcquisitionSourcesMutation,
  setAcquisitionSourceEnabledMutation,
  testAcquisitionSourceMutation,
  unlinkAcquisitionSourceMutation,
  updateAcquisitionSourceMutation,
  type AcquisitionSourceRow,
  type AcquisitionSourceTestStatus,
  type DownloadClientOption,
} from "@/lib/graphql/acquisition-sources";
import { hasGraphQlErrorCode } from "@/lib/graphql/error-message";
import {
  ACQUISITION_SOURCE_TEST_TAGS,
  acquisitionSourceErrorMessage,
  isSourceRevisionConflict,
} from "@/lib/utils/acquisition-source-error-message";
import {
  moveSourceOrder,
  sourcePageWindow,
} from "@/lib/utils/acquisition-sources";
import { documentHidden } from "@/lib/utils/catalog-page-refresher";

const PAGE_SIZE = 50;

type SourceDialog =
  | { kind: "create" | "link" }
  | { kind: "edit" | "unlink"; source: AcquisitionSourceRow };

export function SettingsAcquisitionSourcesContainer({
  canCreate,
}: {
  canCreate: boolean;
}) {
  const t = useTranslate();
  const client = useClient();
  const [visible, setVisible] = useState(() => !documentHidden());
  const [page, setPage] = useState(0);
  const [dialog, setDialog] = useState<SourceDialog | null>(null);
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [testError, setTestError] = useState<{
    name: string;
    message: string;
  } | null>(null);
  const [announcement, setAnnouncement] = useState<{
    message: string;
    show?: boolean;
  } | null>(null);
  const dialogSuccess = useRef<{ message: string; focusList?: boolean } | null>(
    null,
  );
  const mutating = useRef(false);
  const activeTests = useRef(new Set<string>());
  const [testing, setTesting] = useState<ReadonlySet<string>>(new Set());
  const listFocus = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onVisibility = () => setVisible(!documentHidden());
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, []);

  // Include a neighbor on each side so boundary moves use the same snapshot
  // of the order and revisions as the current page.
  const { offset, skip, queryOffset, first } = sourcePageWindow(
    page,
    PAGE_SIZE,
  );
  const [list, reloadList] = useQuery<{
    acquisitionSources: { nodes: AcquisitionSourceRow[] };
  }>({
    query: acquisitionSourcesQuery,
    variables: { first, offset: queryOffset },
    pause: !visible,
    requestPolicy: "network-only",
  });

  const listIsCurrent = list.operation?.variables?.offset === queryOffset;
  const rows = listIsCurrent ? list.data?.acquisitionSources.nodes : undefined;
  const hasNext = (rows?.length ?? 0) > PAGE_SIZE + skip;
  const hasRows = (rows?.length ?? 0) > skip;
  const loading = !listIsCurrent || list.fetching || list.stale || !visible;
  const listError = listIsCurrent ? list.error : undefined;

  const [downloads, reloadDownloads] = useQuery<{
    downloadClientConfigs: DownloadClientOption[];
  }>({
    query: acquisitionSourceClientsQuery,
    pause:
      !visible ||
      !(
        dialog?.kind === "create" ||
        rows?.slice(skip, skip + PAGE_SIZE).some((row) => row.downloadClientId)
      ),
    requestPolicy: "network-only",
  });

  const clients = downloads.data?.downloadClientConfigs ?? [];
  const clientNames = new Map(clients.map(({ id, name }) => [id, name]));
  const clientError = downloads.error
    ? acquisitionSourceErrorMessage(
        downloads.error,
        t("acquisitionSources.loadError"),
        t,
      )
    : null;
  const noAccess = hasGraphQlErrorCode(listError, "UNAUTHORIZED");

  function openDialog(next: SourceDialog | null) {
    setActionError(null);
    setAnnouncement(null);
    setDialog(next);
  }

  function goToPage(next: number) {
    setActionError(null);
    setAnnouncement(null);
    setPage(next);
  }

  function onDialogCloseAutoFocus(event: Event) {
    const success = dialogSuccess.current;
    dialogSuccess.current = null;
    if (!success) return;
    if (success.focusList && listFocus.current) {
      event.preventDefault();
      listFocus.current.focus();
    }
    setAnnouncement({ message: success.message });
  }

  function mutate(
    query: string,
    variables: Record<string, unknown>,
    afterSaved?: () => void,
  ) {
    if (mutating.current || !visible || documentHidden()) return;
    mutating.current = true;
    setBusy(true);
    setActionError(null);
    setAnnouncement(null);
    const reportError = (error: unknown) => {
      const conflict = isSourceRevisionConflict(error);
      if (conflict && query === reorderAcquisitionSourcesMutation) {
        // Stays until the next action: the reload it explains is often instant.
        setAnnouncement({
          message: t("acquisitionSources.conflict"),
          show: true,
        });
      } else {
        setActionError(
          conflict && dialog?.kind === "edit"
            ? t("acquisitionSources.editConflict")
            : acquisitionSourceErrorMessage(
                error,
                t("acquisitionSources.saveError"),
                t,
              ),
        );
      }
      if (conflict && !documentHidden())
        reloadList({ requestPolicy: "network-only" });
    };
    return client
      .mutation<Record<string, unknown>>(query, variables)
      .toPromise()
      .then(({ error, data }) => {
        if (error) {
          reportError(error);
          return;
        }
        if (!data || !Object.values(data).some(Boolean)) {
          setActionError(t("acquisitionSources.saveError"));
          return;
        }
        afterSaved?.();
        setDialog(null);
        if (!documentHidden()) reloadList({ requestPolicy: "network-only" });
      })
      .catch(reportError)
      .finally(() => {
        mutating.current = false;
        setBusy(false);
      });
  }

  function move(source: AcquisitionSourceRow, targetId: string) {
    if (!rows || loading) return;
    const order = moveSourceOrder(rows, source.id, targetId);
    if (!order) return;

    const targetIndex = rows.findIndex(({ id }) => id === targetId);
    const movesOffPage = targetIndex < skip || targetIndex >= skip + PAGE_SIZE;
    void mutate(reorderAcquisitionSourcesMutation, { order }, () => {
      setAnnouncement({
        message: t("acquisitionSources.moved", {
          name: source.name ?? t("label.unknown"),
          position: offset + targetIndex - skip + 1,
        }),
        show: true,
      });
      if (movesOffPage) listFocus.current?.focus();
    });
  }

  function save(input: object) {
    function reportSaved() {
      dialogSuccess.current = { message: t("acquisitionSources.saved") };
    }
    if (dialog?.kind === "create") {
      void mutate(createAcquisitionSourceMutation, { input }, reportSaved);
    } else if (dialog?.kind === "edit") {
      if (!Object.keys(input).length) {
        openDialog(null);
        return;
      }
      void mutate(
        updateAcquisitionSourceMutation,
        { id: dialog.source.id, input },
        reportSaved,
      );
    }
  }

  function toggle(source: AcquisitionSourceRow) {
    const enabled = !source.enabled;
    void mutate(
      setAcquisitionSourceEnabledMutation,
      { id: source.id, enabled },
      () => {
        setAnnouncement({
          message: t(
            enabled
              ? "acquisitionSources.enabled"
              : "acquisitionSources.disabled",
            {
              name: source.name ?? t("label.unknown"),
            },
          ),
        });
      },
    );
  }

  async function testSource(source: AcquisitionSourceRow) {
    const active = activeTests.current;
    if (
      mutating.current ||
      loading ||
      documentHidden() ||
      active.has(source.id)
    )
      return;
    active.add(source.id);
    setTesting(new Set(active));
    setTestError(null);
    setAnnouncement(null);
    const name = source.name ?? t("label.unknown");
    const fallback = t("acquisitionSources.testError");
    try {
      const { error, data } = await client
        .mutation<{
          testAcquisitionSource: { status: AcquisitionSourceTestStatus };
        }>(testAcquisitionSourceMutation, { id: source.id })
        .toPromise();
      if (error) throw error;
      if (!data?.testAcquisitionSource) {
        setTestError({ name, message: fallback });
        return;
      }
      setAnnouncement({
        message: t("acquisitionSources.testAnnouncement", {
          name,
          result: t(
            ACQUISITION_SOURCE_TEST_TAGS[data.testAcquisitionSource.status].key,
          ),
        }),
      });
      if (!documentHidden()) reloadList({ requestPolicy: "network-only" });
    } catch (error) {
      setTestError({
        name,
        message: acquisitionSourceErrorMessage(error, fallback, t),
      });
      if (isSourceRevisionConflict(error) && !documentHidden()) {
        reloadList({ requestPolicy: "network-only" });
      }
    } finally {
      active.delete(source.id);
      setTesting(new Set(active));
    }
  }

  const disabled = busy || loading || !!listError;

  return (
    <section
      aria-label={t("settings.sources")}
      className="@container min-w-0 space-y-4"
    >
      {noAccess ? (
        <p role="alert" className="text-sm text-muted-foreground">
          {t("status.permissionDenied")}
        </p>
      ) : (
        <>
          <div className="flex flex-wrap items-center justify-between gap-3">
            <p className="text-sm text-muted-foreground">
              {t("acquisitionSources.eligibility")}
            </p>
            <div className="flex flex-wrap gap-2">
              <Button
                type="button"
                variant="outline"
                className="h-auto min-h-9 whitespace-normal aria-disabled:opacity-50"
                aria-disabled={disabled}
                onClick={() => {
                  if (!disabled) openDialog({ kind: "link" });
                }}
              >
                <Link2 aria-hidden="true" />
                {t("acquisitionSources.link")}
              </Button>
              <Button
                type="button"
                className="h-auto min-h-9 whitespace-normal aria-disabled:opacity-50"
                aria-disabled={disabled || !canCreate}
                title={!canCreate ? t("status.permissionDenied") : undefined}
                onClick={() => {
                  if (!disabled && canCreate) openDialog({ kind: "create" });
                }}
              >
                <Plus aria-hidden="true" />
                {t("acquisitionSources.create")}
              </Button>
            </div>
          </div>
          {!canCreate && (
            <p className="text-xs text-muted-foreground">
              {t("acquisitionSources.createPermission")}
            </p>
          )}
          <p
            className={
              announcement?.show
                ? "rounded-md border bg-card px-3 py-2 text-sm"
                : "sr-only"
            }
            role="status"
          >
            {announcement?.message}
          </p>
          {!dialog && actionError && (
            <p role="alert" className="wrap-anywhere text-sm text-destructive">
              {actionError}
            </p>
          )}
          {testError && (
            <p role="alert" className="wrap-anywhere text-sm text-destructive">
              {`${testError.name} · ${testError.message}`}
            </p>
          )}
          <div
            ref={listFocus}
            tabIndex={-1}
            role="group"
            aria-label={t("settings.sources")}
            className="space-y-3 rounded-md"
          >
            {listError ? (
              <div className="flex flex-wrap items-center gap-2">
                <p
                  role="alert"
                  className="wrap-anywhere text-sm text-destructive"
                >
                  {acquisitionSourceErrorMessage(
                    listError,
                    t("acquisitionSources.loadError"),
                    t,
                  )}
                </p>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={!visible || list.fetching}
                  onClick={() => reloadList({ requestPolicy: "network-only" })}
                >
                  {t("label.retry")}
                </Button>
              </div>
            ) : rows && hasRows ? (
              <AcquisitionSourcesList
                ordered={rows}
                offset={offset}
                first={skip}
                pageSize={PAGE_SIZE}
                clients={clientNames}
                busy={disabled}
                testing={testing}
                onTest={(source) => void testSource(source)}
                onMove={move}
                onEdit={(source) => openDialog({ kind: "edit", source })}
                onToggle={toggle}
                onUnlink={(source) => openDialog({ kind: "unlink", source })}
              />
            ) : (
              <p
                role="status"
                className="rounded-lg border border-dashed px-4 py-6 text-sm text-muted-foreground"
              >
                {t(
                  loading
                    ? "label.loading"
                    : page === 0
                      ? "acquisitionSources.empty"
                      : "catalogSources.emptyPage",
                )}
              </p>
            )}
            {clientError && hasRows && dialog?.kind !== "create" && (
              <div className="flex flex-wrap items-center gap-2 text-sm">
                <p role="alert">{clientError}</p>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={!visible || downloads.fetching}
                  onClick={() =>
                    reloadDownloads({ requestPolicy: "network-only" })
                  }
                >
                  {t("label.retry")}
                </Button>
              </div>
            )}
            {(page > 0 || hasNext) && (
              <nav
                aria-label={t("acquisitionSources.pagination")}
                className="flex flex-wrap items-center gap-2"
              >
                <Button
                  variant="outline"
                  size="sm"
                  disabled={busy || !visible || page === 0}
                  onClick={() => goToPage(page - 1)}
                >
                  {t("lists.detail.previousPage")}
                </Button>
                <span role="status" className="text-sm text-muted-foreground">
                  {t("catalogSources.pageNumber", { page: page + 1 })}
                </span>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={disabled || !hasNext}
                  onClick={() => goToPage(page + 1)}
                >
                  {t("lists.detail.nextPage")}
                </Button>
              </nav>
            )}
          </div>
        </>
      )}

      {!noAccess && (dialog?.kind === "create" || dialog?.kind === "edit") && (
        <AcquisitionSourceEditor
          source={dialog.kind === "edit" ? dialog.source : null}
          clients={clients}
          clientsLoading={downloads.fetching}
          clientsError={clientError}
          onRetryClients={() =>
            reloadDownloads({ requestPolicy: "network-only" })
          }
          busy={busy}
          error={actionError}
          visible={visible}
          onClose={() => openDialog(null)}
          onCloseAutoFocus={onDialogCloseAutoFocus}
          onSave={save}
        />
      )}
      {!noAccess && dialog?.kind === "link" && (
        <LinkAcquisitionSourceDialog
          busy={busy}
          error={actionError}
          visible={visible}
          onClose={() => openDialog(null)}
          onCloseAutoFocus={onDialogCloseAutoFocus}
          onLink={(nativeRef) =>
            void mutate(linkAcquisitionSourceMutation, { nativeRef }, () => {
              dialogSuccess.current = {
                message: t("acquisitionSources.linked"),
              };
            })
          }
        />
      )}
      {!noAccess && dialog?.kind === "unlink" && (
        <ConfirmDialog
          open
          title={t("acquisitionSources.unlink")}
          description={t("acquisitionSources.unlinkConfirm")}
          cancelLabel={t("label.cancel")}
          confirmLabel={t("acquisitionSources.unlink")}
          confirmDisabled={!visible}
          isBusy={busy}
          onCloseAutoFocus={onDialogCloseAutoFocus}
          onCancel={() => {
            if (!busy) openDialog(null);
          }}
          onConfirm={() =>
            mutate(
              unlinkAcquisitionSourceMutation,
              { id: dialog.source.id },
              () => {
                dialogSuccess.current = {
                  message: t("acquisitionSources.unlinked"),
                  focusList: true,
                };
              },
            )
          }
        >
          {actionError && (
            <p role="alert" className="wrap-anywhere text-sm text-destructive">
              {actionError}
            </p>
          )}
        </ConfirmDialog>
      )}
    </section>
  );
}
