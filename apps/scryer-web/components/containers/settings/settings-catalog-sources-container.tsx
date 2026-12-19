import * as React from "react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { CatalogSourceEditorDialog } from "@/components/views/settings/catalog-sources/catalog-source-editor-dialog";
import { CatalogSourceSnapshotsDialog } from "@/components/views/settings/catalog-sources/catalog-source-snapshots-dialog";
import { CatalogSourcesSection } from "@/components/views/settings/catalog-sources/catalog-sources-section";
import { useGlobalStatus } from "@/lib/context/global-status-context";
import { useReactiveRefresh } from "@/lib/context/reactive-refresh-context";
import { useTranslate } from "@/lib/context/translate-context";
import {
  archiveCatalogSourceMutation,
  catalogSourceLatestSnapshotQuery,
  catalogSourcesQuery,
  createCatalogSourceMutation,
  syncCatalogSourceMutation,
  unarchiveCatalogSourceMutation,
  updateCatalogSourceMutation,
  uploadCatalogSourceMutation,
} from "@/lib/graphql/catalog-sources";
import { useBackoffPoller } from "@/lib/hooks/use-backoff-poller";
import {
  type DomainEvent,
  forEventTypes,
} from "@/lib/reactive/domain-event-feed";
import {
  catalogSourceErrorMessage,
  catalogSourceReasonText,
} from "@/lib/utils/catalog-source-error-message";
import {
  CATALOG_SOURCE_EVENT_TYPES,
  CATALOG_SOURCE_PAGE_SIZE,
  type CatalogLatestSnapshot,
  type CatalogListLoad,
  type CatalogPage,
  type CatalogSource,
  type CatalogSourceDraft,
  type CatalogSyncSettlement,
  catalogPageNumber,
  catalogSourceInputFromDraft,
  catalogSyncSettlementFromEvent,
  catalogSyncSettlementFromLatest,
  catalogUploadSizeErrorKey,
  currentCatalogCursor,
  draftFromCatalogSource,
  emptyCatalogSourceDraft,
  firstCatalogPage,
  nextCatalogPage,
  previousCatalogPage,
} from "@/lib/utils/catalog-sources";

/** A sync this page started and still waits on. */
type SyncInFlight = { snapshotId: string; name: string };

type SyncStartedPayload = { sourceId: string; snapshotId: string };

const NO_SYNCS_IN_FLIGHT: ReadonlyMap<string, SyncInFlight> = new Map();

/**
 * The live feed normally says when a sync ends. These polls only cover a
 * feed that never connects or misses the event, and stop once no sync this
 * page started is left; a hidden tab holds them until it is shown again.
 */
const SYNC_BACKSTOP_DELAYS_MS = [5_000, 10_000, 20_000, 30_000, 60_000];

const catalogSourceEvents = forEventTypes(...CATALOG_SOURCE_EVENT_TYPES);

/** The source id a catalog source event is about, if it names one. */
function eventSourceId(event: DomainEvent): string | null {
  const payload = event.payloadJson as
    { data?: { source_id?: unknown } } | null | undefined;
  const sourceId = payload?.data?.source_id;
  return typeof sourceId === "string" ? sourceId : null;
}

export function SettingsCatalogSourcesContainer() {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();
  const { registerReactiveRefresh } = useReactiveRefresh();

  const [includeArchived, setIncludeArchived] = React.useState(false);
  const [paging, setPaging] = React.useState(firstCatalogPage);
  const [load, setLoad] = React.useState<CatalogListLoad<CatalogSource>>({
    loading: true,
    error: null,
    page: null,
  });
  const [draft, setDraft] = React.useState<CatalogSourceDraft | null>(null);
  const [editedSource, setEditedSource] = React.useState<CatalogSource | null>(
    null,
  );
  const [saving, setSaving] = React.useState(false);
  const [editorError, setEditorError] = React.useState<string | null>(null);
  const [pendingArchive, setPendingArchive] =
    React.useState<CatalogSource | null>(null);
  const [archiving, setArchiving] = React.useState(false);
  const [historySource, setHistorySource] =
    React.useState<CatalogSource | null>(null);
  const [historyVersion, setHistoryVersion] = React.useState(0);
  const [busyId, setBusyId] = React.useState<string | null>(null);
  // The ref is what callbacks read; the state mirrors it for rendering.
  const inFlightRef = React.useRef(NO_SYNCS_IN_FLIGHT);
  const [inFlight, setInFlight] = React.useState(NO_SYNCS_IN_FLIGHT);
  // Sources this page just changed and already shows as saved, so the live
  // event of that change does not read the page again right after.
  const appliedChangesRef = React.useRef(new Set<string>());
  const uploadInputRef = React.useRef<HTMLInputElement>(null);
  const uploadTargetRef = React.useRef<CatalogSource | null>(null);
  const readTicket = React.useRef(0);

  const cursor = currentCatalogCursor(paging);

  const reload = React.useCallback(async () => {
    const ticket = ++readTicket.current;
    setLoad((current) => ({ ...current, loading: true }));
    const result = await client
      .query<{ catalogSources?: CatalogPage<CatalogSource> | null }>(
        catalogSourcesQuery,
        { limit: CATALOG_SOURCE_PAGE_SIZE, cursor, includeArchived },
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (ticket !== readTicket.current) return;
    const page = result.data?.catalogSources;
    if (result.error || !page) {
      setLoad((current) => ({
        loading: false,
        error: catalogSourceErrorMessage(
          result.error,
          t,
          t("catalogSources.loadError"),
        ),
        page: current.page,
      }));
      return;
    }
    setLoad({ loading: false, error: null, page });
  }, [client, cursor, includeArchived, t]);

  React.useEffect(() => {
    void reload();
  }, [reload]);

  const reloadRef = React.useRef(reload);
  React.useEffect(() => {
    reloadRef.current = reload;
  }, [reload]);

  const setTracked = React.useCallback(
    (next: ReadonlyMap<string, SyncInFlight>) => {
      inFlightRef.current = next;
      setInFlight(next);
    },
    [],
  );

  /** Says how a sync this page started ended and stops waiting on it. */
  const settle = React.useCallback(
    (sourceId: string, settlement: CatalogSyncSettlement | "unknown") => {
      const tracked = inFlightRef.current.get(sourceId);
      if (!tracked) return;
      const next = new Map(inFlightRef.current);
      next.delete(sourceId);
      setTracked(next);
      setHistoryVersion((current) => current + 1);
      if (settlement === "unknown") {
        showStatus(t("catalogSources.syncEnded", { name: tracked.name }));
      } else if (settlement.outcome === "ACTIVATED") {
        showStatus(t("catalogSources.syncActivated", { name: tracked.name }), {
          level: "SUCCESS",
        });
      } else {
        showStatus(
          t("catalogSources.syncFailed", {
            name: tracked.name,
            reason: settlement.reason
              ? catalogSourceReasonText(settlement.reason, t)
              : t("catalogSources.reasonUnknown"),
          }),
          { level: "ERROR" },
        );
      }
    },
    [setTracked, showStatus, t],
  );

  /** Asks each source this page waits on how its newest sync stands. */
  const probeInFlight = React.useCallback(async (): Promise<boolean> => {
    const waiting = [...inFlightRef.current];
    if (waiting.length === 0) return false;
    const answers = await Promise.all(
      waiting.map(async ([sourceId, tracked]) => {
        const result = await client
          .query<{
            catalogSourceSnapshots?: {
              items: CatalogLatestSnapshot[];
            } | null;
          }>(
            catalogSourceLatestSnapshotQuery,
            { sourceId },
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (result.error || !result.data?.catalogSourceSnapshots) {
          return null;
        }
        const latest = result.data.catalogSourceSnapshots.items[0] ?? null;
        return {
          sourceId,
          settlement: catalogSyncSettlementFromLatest(
            tracked.snapshotId,
            latest,
          ),
        };
      }),
    );
    let settledAny = false;
    for (const answer of answers) {
      if (answer === null || answer.settlement === "pending") continue;
      settle(answer.sourceId, answer.settlement);
      settledAny = true;
    }
    if (settledAny) void reloadRef.current();
    return inFlightRef.current.size > 0;
  }, [client, settle]);

  const syncPoller = useBackoffPoller(SYNC_BACKSTOP_DELAYS_MS, probeInFlight);

  const handleCatalogEvents = React.useCallback(
    (events: readonly DomainEvent[] | null) => {
      if (events === null) {
        // What changed is unknown, so read the page and every waiting sync.
        void reloadRef.current();
        void probeInFlight();
        return;
      }
      let needsReload = false;
      for (const event of events) {
        const settlement = catalogSyncSettlementFromEvent(event);
        if (settlement) {
          for (const [sourceId, tracked] of inFlightRef.current) {
            if (tracked.snapshotId === settlement.snapshotId) {
              settle(sourceId, settlement);
            }
          }
          needsReload = true;
          continue;
        }
        const sourceId = eventSourceId(event);
        if (sourceId !== null && appliedChangesRef.current.delete(sourceId)) {
          continue;
        }
        needsReload = true;
      }
      if (needsReload) {
        void reloadRef.current();
        setHistoryVersion((current) => current + 1);
      }
    },
    [probeInFlight, settle],
  );

  const handleCatalogEventsRef = React.useRef(handleCatalogEvents);
  React.useEffect(() => {
    handleCatalogEventsRef.current = handleCatalogEvents;
  }, [handleCatalogEvents]);

  React.useEffect(
    () =>
      registerReactiveRefresh({
        aliasKey: "settings:catalog-sources",
        predicate: catalogSourceEvents,
        run: (events) => handleCatalogEventsRef.current(events),
      }),
    [registerReactiveRefresh],
  );

  /** Puts a source the server just returned into the page shown. */
  const applySaved = React.useCallback(
    (saved: CatalogSource) => {
      appliedChangesRef.current.add(saved.id);
      setLoad((current) => {
        if (!current.page) return current;
        const hidden = saved.archivedAt !== null && !includeArchived;
        const items = hidden
          ? current.page.items.filter((item) => item.id !== saved.id)
          : current.page.items.map((item) =>
              item.id === saved.id ? saved : item,
            );
        return { ...current, page: { ...current.page, items } };
      });
    },
    [includeArchived],
  );

  const track = React.useCallback(
    (source: CatalogSource, started: SyncStartedPayload) => {
      const next = new Map(inFlightRef.current);
      next.set(source.id, {
        snapshotId: started.snapshotId,
        name: source.name,
      });
      setTracked(next);
      syncPoller.restart();
      showStatus(t("catalogSources.syncStarted", { name: source.name }));
    },
    [setTracked, showStatus, syncPoller, t],
  );

  const handleSync = React.useCallback(
    async (source: CatalogSource) => {
      setBusyId(source.id);
      try {
        const result = await client
          .mutation<{ syncCatalogSource?: SyncStartedPayload | null }>(
            syncCatalogSourceMutation,
            { id: source.id },
          )
          .toPromise();
        const started = result.data?.syncCatalogSource;
        if (result.error || !started) {
          showStatus(
            catalogSourceErrorMessage(
              result.error,
              t,
              t("catalogSources.syncStartError"),
            ),
            { level: "ERROR" },
          );
          return;
        }
        track(source, started);
      } catch {
        showStatus(t("catalogSources.syncStartError"), { level: "ERROR" });
      } finally {
        setBusyId(null);
      }
    },
    [client, showStatus, t, track],
  );

  const handleUploadRequest = React.useCallback((source: CatalogSource) => {
    uploadTargetRef.current = source;
    uploadInputRef.current?.click();
  }, []);

  const handleUploadChosen = React.useCallback(
    async (event: React.ChangeEvent<HTMLInputElement>) => {
      const file = event.target.files?.[0] ?? null;
      // Clear the picker so choosing the same file again still fires.
      event.target.value = "";
      const source = uploadTargetRef.current;
      uploadTargetRef.current = null;
      if (!file || !source) return;
      const sizeErrorKey = catalogUploadSizeErrorKey(file.size);
      if (sizeErrorKey) {
        showStatus(t(sizeErrorKey), { level: "ERROR" });
        return;
      }
      setBusyId(source.id);
      try {
        const result = await client
          .mutation<{ uploadCatalogSource?: SyncStartedPayload | null }>(
            uploadCatalogSourceMutation,
            { id: source.id, file },
          )
          .toPromise();
        const started = result.data?.uploadCatalogSource;
        if (result.error || !started) {
          showStatus(
            catalogSourceErrorMessage(
              result.error,
              t,
              t("catalogSources.uploadError"),
            ),
            { level: "ERROR" },
          );
          return;
        }
        track(source, started);
      } catch {
        showStatus(t("catalogSources.uploadError"), { level: "ERROR" });
      } finally {
        setBusyId(null);
      }
    },
    [client, showStatus, t, track],
  );

  const openCreate = React.useCallback(() => {
    setEditedSource(null);
    setEditorError(null);
    setDraft(emptyCatalogSourceDraft());
  }, []);

  const openEdit = React.useCallback((source: CatalogSource) => {
    setEditedSource(source);
    setEditorError(null);
    setDraft(draftFromCatalogSource(source));
  }, []);

  const closeEditor = React.useCallback(() => {
    setDraft(null);
    setEditedSource(null);
    setEditorError(null);
  }, []);

  const handleSave = React.useCallback(async () => {
    if (!draft) return;
    const built = catalogSourceInputFromDraft(draft);
    if (built.kind === "invalid") {
      setEditorError(t(built.errorKey));
      return;
    }
    setSaving(true);
    setEditorError(null);
    try {
      if (built.kind === "create") {
        const result = await client
          .mutation<{ createCatalogSource?: CatalogSource | null }>(
            createCatalogSourceMutation,
            { input: built.input },
          )
          .toPromise();
        const created = result.data?.createCatalogSource;
        if (result.error || !created) {
          setEditorError(
            catalogSourceErrorMessage(
              result.error,
              t,
              t("catalogSources.saveError"),
            ),
          );
          return;
        }
        // Where a new source lands depends on the order by name, so the
        // page is read again rather than guessed.
        appliedChangesRef.current.add(created.id);
        closeEditor();
        showStatus(t("catalogSources.created", { name: created.name }), {
          level: "SUCCESS",
        });
        void reload();
        return;
      }
      const result = await client
        .mutation<{ updateCatalogSource?: CatalogSource | null }>(
          updateCatalogSourceMutation,
          { input: built.input },
        )
        .toPromise();
      const updated = result.data?.updateCatalogSource;
      if (result.error || !updated) {
        setEditorError(
          catalogSourceErrorMessage(
            result.error,
            t,
            t("catalogSources.saveError"),
          ),
        );
        return;
      }
      applySaved(updated);
      closeEditor();
      showStatus(t("catalogSources.saved", { name: updated.name }), {
        level: "SUCCESS",
      });
    } catch {
      setEditorError(t("catalogSources.saveError"));
    } finally {
      setSaving(false);
    }
  }, [applySaved, client, closeEditor, draft, reload, showStatus, t]);

  const confirmArchiveToggle = React.useCallback(async () => {
    const source = pendingArchive;
    if (!source) return;
    const unarchiving = source.archivedAt !== null;
    setArchiving(true);
    try {
      const result = unarchiving
        ? await client
            .mutation<{ unarchiveCatalogSource?: CatalogSource | null }>(
              unarchiveCatalogSourceMutation,
              { id: source.id },
            )
            .toPromise()
        : await client
            .mutation<{ archiveCatalogSource?: CatalogSource | null }>(
              archiveCatalogSourceMutation,
              { id: source.id },
            )
            .toPromise();
      const data = result.data as
        | {
            unarchiveCatalogSource?: CatalogSource | null;
            archiveCatalogSource?: CatalogSource | null;
          }
        | undefined;
      const saved = unarchiving
        ? data?.unarchiveCatalogSource
        : data?.archiveCatalogSource;
      if (result.error || !saved) {
        showStatus(
          catalogSourceErrorMessage(
            result.error,
            t,
            t("catalogSources.archiveError"),
          ),
          { level: "ERROR" },
        );
        return;
      }
      applySaved(saved);
      if (!unarchiving && inFlightRef.current.has(source.id)) {
        // Archiving fails the sync it interrupts, which the archive message
        // already explains; nothing is left to wait on.
        const next = new Map(inFlightRef.current);
        next.delete(source.id);
        setTracked(next);
      }
      showStatus(
        unarchiving
          ? t("catalogSources.unarchivedStatus", { name: saved.name })
          : t("catalogSources.archivedStatus", { name: saved.name }),
        { level: "SUCCESS" },
      );
      setPendingArchive(null);
    } catch {
      showStatus(t("catalogSources.archiveError"), { level: "ERROR" });
    } finally {
      setArchiving(false);
    }
  }, [applySaved, client, pendingArchive, setTracked, showStatus, t]);

  const handleIncludeArchivedChange = React.useCallback((next: boolean) => {
    setIncludeArchived(next);
    setPaging(firstCatalogPage());
  }, []);

  const handleRetry = React.useCallback(() => {
    // A stale cursor cannot be read again, so a retry starts from page one.
    if (catalogPageNumber(paging) > 1) {
      setPaging(firstCatalogPage());
    } else {
      void reload();
    }
  }, [paging, reload]);

  const nextCursor = load.page?.nextCursor ?? null;
  const syncingIds = React.useMemo(() => new Set(inFlight.keys()), [inFlight]);
  const archiveTarget = pendingArchive;
  const unarchivingTarget = archiveTarget?.archivedAt != null;

  return (
    <>
      <CatalogSourcesSection
        load={load}
        pageNumber={catalogPageNumber(paging)}
        includeArchived={includeArchived}
        syncingIds={syncingIds}
        busyId={busyId}
        onIncludeArchivedChange={handleIncludeArchivedChange}
        onRetry={handleRetry}
        onPreviousPage={() =>
          setPaging((current) => previousCatalogPage(current))
        }
        onNextPage={() =>
          setPaging((current) => nextCatalogPage(current, nextCursor))
        }
        onCreate={openCreate}
        onEdit={openEdit}
        onArchiveToggle={setPendingArchive}
        onSync={(source) => void handleSync(source)}
        onUpload={handleUploadRequest}
        onShowHistory={setHistorySource}
      />
      <input
        ref={uploadInputRef}
        id="settings-catalog-source-upload-input"
        type="file"
        accept=".m3u,.m3u8"
        className="hidden"
        onChange={(event) => void handleUploadChosen(event)}
      />
      <CatalogSourceEditorDialog
        draft={draft}
        hasStoredUrl={editedSource?.hasUrl ?? false}
        saving={saving}
        error={editorError}
        onChange={setDraft}
        onSubmit={() => void handleSave()}
        onClose={closeEditor}
      />
      <CatalogSourceSnapshotsDialog
        source={historySource}
        refreshVersion={historyVersion}
        onClose={() => setHistorySource(null)}
      />
      <ConfirmDialog
        open={archiveTarget !== null}
        title={
          unarchivingTarget
            ? t("catalogSources.unarchiveConfirmTitle")
            : t("catalogSources.archiveConfirmTitle")
        }
        description={
          unarchivingTarget
            ? t("catalogSources.unarchiveConfirm", {
                name: archiveTarget?.name ?? "",
              })
            : t("catalogSources.archiveConfirm", {
                name: archiveTarget?.name ?? "",
              })
        }
        confirmLabel={
          unarchivingTarget
            ? t("catalogSources.unarchive")
            : t("catalogSources.archive")
        }
        cancelLabel={t("label.cancel")}
        confirmButtonId="settings-catalog-source-archive-confirm"
        confirmButtonVariant={unarchivingTarget ? "primary" : "destructive"}
        isBusy={archiving}
        onConfirm={confirmArchiveToggle}
        onCancel={() => setPendingArchive(null)}
      />
    </>
  );
}
