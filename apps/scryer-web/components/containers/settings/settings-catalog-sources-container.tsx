import * as React from "react";
import { useClient } from "urql";

import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { CatalogComparisonDialog } from "@/components/containers/settings/catalog-comparison-container";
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
  catalogSourceAccountsQuery,
  checkCatalogSourceAccountMutation,
  syncCatalogSourceMutation,
  unarchiveCatalogSourceMutation,
  uploadCatalogSourceMutation,
} from "@/lib/graphql/catalog-sources";
import {
  type CatalogSourceEditor,
  saveCatalogSourceEditor,
  sourceSettingsChanged,
} from "@/lib/graphql/catalog-source-editor";
import { useBackoffPoller } from "@/lib/hooks/use-backoff-poller";
import { useCatalogSourceSnapshots } from "@/lib/hooks/use-catalog-source-snapshots";
import {
  type DomainEvent,
  forEventTypes,
} from "@/lib/reactive/domain-event-feed";
import {
  type CatalogPageReadRequest,
  type CatalogProbeResult,
  createCatalogPageRefresher,
  createSharedCatalogProbe,
  documentHidden,
} from "@/lib/utils/catalog-page-refresher";
import {
  type CatalogAccount,
  type CatalogAccountDraft,
  accountChange,
  accountDraftBlank,
  draftFromAccount,
  newAccountDraft,
} from "@/lib/utils/catalog-source-accounts";
import {
  catalogSourceErrorMessage,
  catalogSourcePageCursorRefused,
  catalogSourceRefusalKey,
  catalogSourceReasonText,
} from "@/lib/utils/catalog-source-error-message";
import {
  CATALOG_SOURCE_EVENT_TYPES,
  CATALOG_SOURCE_PAGE_SIZE,
  EMPTY_CATALOG_SYNC_WATCH,
  type CatalogLatestSnapshot,
  type CatalogListLoad,
  type CatalogPage,
  type CatalogSource,
  type CatalogSourceDraft,
  type CatalogSourceListItem,
  type CatalogSyncSettlement,
  type CatalogSyncWatch,
  type CatalogTrackedSync,
  catalogPageNumber,
  catalogSyncAnswered,
  catalogSyncEventStep,
  catalogSyncPollStep,
  catalogSyncSettlementFromEvent,
  catalogSyncSettlementFromLatest,
  catalogUploadSizeErrorKey,
  currentCatalogCursor,
  draftFromCatalogSource,
  emptyCatalogSourceDraft,
  firstCatalogPage,
  forgetCatalogSync,
  nextCatalogPage,
  previousCatalogPage,
} from "@/lib/utils/catalog-sources";
import { createCatalogSourcesRefresh } from "@/lib/utils/catalog-sources-refresh";

type SyncStartedPayload = { snapshotId: string };

/** What a change of a source answers with. */
type SavedCatalogSource = { id: string; name: string };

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

/** What the page reads with: the page shown and the archived filter. */
type PageParams = {
  cursor: string | null;
  pageNumber: number;
  includeArchived: boolean;
};

export function SettingsCatalogSourcesContainer() {
  const client = useClient();
  const t = useTranslate();
  const showStatus = useGlobalStatus();
  const { registerReactiveRefresh } = useReactiveRefresh();

  const [includeArchived, setIncludeArchived] = React.useState(false);
  const [paging, setPaging] = React.useState(firstCatalogPage);
  const [load, setLoad] = React.useState<
    CatalogListLoad<CatalogSourceListItem>
  >({
    loading: true,
    error: null,
    page: null,
  });
  const [editor, setEditor] = React.useState<CatalogSourceEditor | null>(null);
  const [accountsLoading, setAccountsLoading] = React.useState(false);
  const [accountsError, setAccountsError] = React.useState<string | null>(null);
  const [sourceUnconfirmed, setSourceUnconfirmed] = React.useState(false);
  const accountReadTicket = React.useRef(0);
  const [checking, setChecking] = React.useState<string | null>(null);
  const savingRef = React.useRef(false);
  const [now, setNow] = React.useState(Date.now);
  const [saving, setSaving] = React.useState(false);
  const [editorError, setEditorError] = React.useState<string | null>(null);
  const [pendingArchive, setPendingArchive] =
    React.useState<CatalogSource | null>(null);
  const [archiving, setArchiving] = React.useState(false);
  const [historySource, setHistorySource] =
    React.useState<CatalogSource | null>(null);
  const [comparisonSource, setComparisonSource] =
    React.useState<CatalogSource | null>(null);
  const [busyId, setBusyId] = React.useState<string | null>(null);
  // The ref is what callbacks read; the state mirrors it for rendering.
  const watchRef = React.useRef(EMPTY_CATALOG_SYNC_WATCH);
  const [watch, setWatch] = React.useState(EMPTY_CATALOG_SYNC_WATCH);
  const historySourceIdRef = React.useRef<string | null>(null);
  const uploadInputRef = React.useRef<HTMLInputElement>(null);
  const uploadTargetRef = React.useRef<CatalogSource | null>(null);
  const readTicket = React.useRef(0);

  const cursor = currentCatalogCursor(paging);
  const pageNumber = catalogPageNumber(paging);
  const paramsRef = React.useRef<PageParams>({
    cursor,
    pageNumber,
    includeArchived,
  });

  /** Reads the page shown; the refresher decides when. */
  const readPage = React.useCallback(
    async ({ resetIfInvalid }: CatalogPageReadRequest) => {
      const ticket = ++readTicket.current;
      const params = paramsRef.current;
      setLoad((current) => ({ ...current, loading: true }));
      const result = await client
        .query<{ catalogSources?: CatalogPage<CatalogSourceListItem> | null }>(
          catalogSourcesQuery,
          {
            limit: CATALOG_SOURCE_PAGE_SIZE,
            cursor: params.cursor,
            includeArchived: params.includeArchived,
          },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (ticket !== readTicket.current) return;
      const page = result.data?.catalogSources;
      // A page beyond the first that can no longer be read, or that a change
      // of this page's own left empty, starts the list over.
      if (
        params.pageNumber > 1 &&
        (catalogSourcePageCursorRefused(result.error) ||
          (resetIfInvalid && page && page.items.length === 0))
      ) {
        setPaging(firstCatalogPage());
        return;
      }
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
      setNow(Date.now());
      setLoad({ loading: false, error: null, page });
    },
    [client, t],
  );

  // The refresher lives as long as the screen; each read calls the latest
  // `readPage` the screen rendered with.
  const [{ latest, refresher }] = React.useState(() => {
    const latest: {
      read: (request: CatalogPageReadRequest) => Promise<unknown>;
    } = { read: () => Promise.resolve() };
    return {
      latest,
      refresher: createCatalogPageRefresher({
        read: (request) => latest.read(request),
        isHidden: documentHidden,
      }),
    };
  });
  // Declared before the effect that starts the first read, so that read
  // already goes through `readPage`.
  React.useEffect(() => {
    latest.read = readPage;
  }, [latest, readPage]);

  // The open history. Its refresher is the one that starts the query, and a
  // refresh cycle holds it like the page while it probes the syncs, so the
  // asks of one cycle, and one queued before the tab was hidden, make one
  // read; it also joins asks made while a read runs and holds them while the
  // tab is hidden.
  const history = useCatalogSourceSnapshots(historySource?.id ?? null);
  const historyReads = history.refresher;

  // Nothing is read once the screen is gone. Declared before the first read,
  // so a screen mounted again reads.
  React.useEffect(() => {
    refresher.start();
    return () => refresher.stop();
  }, [refresher]);

  React.useEffect(() => {
    paramsRef.current = { cursor, pageNumber, includeArchived };
    refresher.restart();
  }, [cursor, includeArchived, pageNumber, refresher]);

  React.useEffect(() => {
    historySourceIdRef.current = historySource?.id ?? null;
  }, [historySource]);

  const setSyncWatch = React.useCallback((next: CatalogSyncWatch) => {
    watchRef.current = next;
    setWatch(next);
  }, []);

  /** Says how a sync this page started ended. */
  const announceEnd = React.useCallback(
    (
      sync: CatalogTrackedSync,
      settlement: CatalogSyncSettlement | "unknown",
    ) => {
      if (settlement === "unknown") {
        showStatus(t("catalogSources.syncEnded", { name: sync.name }));
      } else if (settlement.outcome === "ACTIVATED") {
        showStatus(t("catalogSources.syncActivated", { name: sync.name }), {
          level: "SUCCESS",
        });
      } else {
        showStatus(
          t("catalogSources.syncFailed", {
            name: sync.name,
            reason: settlement.reason
              ? catalogSourceReasonText(settlement.reason, t)
              : t("catalogSources.reasonUnknown"),
          }),
          { level: "ERROR" },
        );
      }
    },
    [showStatus, t],
  );

  /**
   * Asks how the newest snapshot of each source this page waits on stands,
   * by the snapshot each one waits on. Resolves what it found; the refresh
   * cycle reads. An answer that comes after the probe's deadline changes
   * nothing, so the next probe finds the same end again.
   */
  const runProbe = React.useCallback(
    async (isCurrent: () => boolean): Promise<CatalogProbeResult> => {
      const waiting = [...watchRef.current.bySource.values()];
      if (waiting.length === 0) return { read: false, historyTouched: false };
      const answers = await Promise.all(
        waiting.map(async (sync) => {
          const result = await client
            .query<{
              catalogSourceSnapshots?: {
                items: CatalogLatestSnapshot[];
              } | null;
            }>(
              catalogSourceLatestSnapshotQuery,
              { sourceId: sync.sourceId },
              { requestPolicy: "network-only" },
            )
            .toPromise();
          if (result.error || !result.data?.catalogSourceSnapshots) {
            return null;
          }
          const latest = result.data.catalogSourceSnapshots.items[0] ?? null;
          return {
            snapshotId: sync.snapshotId,
            answer: catalogSyncSettlementFromLatest(sync.snapshotId, latest),
          };
        }),
      );
      if (!isCurrent()) return { read: false, historyTouched: false };
      let read = false;
      let historyTouched = false;
      for (const answer of answers) {
        if (answer === null) continue;
        const step = catalogSyncPollStep(
          watchRef.current,
          answer.snapshotId,
          answer.answer,
        );
        setSyncWatch(step.watch);
        if (step.ended) {
          announceEnd(
            step.ended,
            answer.answer === "pending" ? "unknown" : answer.answer,
          );
          // The history follows the same decision as the page.
          if (step.read && step.ended.sourceId === historySourceIdRef.current) {
            historyTouched = true;
          }
        }
        read ||= step.read;
      }
      return { read, historyTouched };
    },
    [announceEnd, client, setSyncWatch],
  );

  // One probe runs at a time and a second caller shares it; a probe that
  // never answers stops holding the reads at its deadline.
  // Each probe calls the latest `runProbe` the screen rendered with; the
  // effect below sets it before any effect that probes runs.
  const [{ latestProbe, probeSyncs }] = React.useState(() => {
    const latestProbe: { run: typeof runProbe } = {
      run: () => Promise.resolve({ read: false, historyTouched: false }),
    };
    return {
      latestProbe,
      probeSyncs: createSharedCatalogProbe((isCurrent) =>
        latestProbe.run(isCurrent),
      ),
    };
  });
  React.useEffect(() => {
    latestProbe.run = runProbe;
  }, [latestProbe, runProbe]);

  // The page, the open history and the refresh cycles, wired so that every
  // cycle holds the refresher that runs each query.
  const [sourcesRefresh] = React.useState(() =>
    createCatalogSourcesRefresh({
      page: refresher,
      history: historyReads,
      probe: probeSyncs,
      isHidden: documentHidden,
    }),
  );
  const { refreshAll, refreshHistory } = sourcesRefresh;

  /**
   * The backstop poll: reads the page and the open history once when a probe
   * saw a sync end. A screen that is gone runs nothing and stops polling.
   */
  const pollSyncs = React.useCallback(async (): Promise<boolean> => {
    const ran = await sourcesRefresh.poll();
    return ran && watchRef.current.bySource.size > 0;
  }, [sourcesRefresh]);

  const syncPoller = useBackoffPoller(SYNC_BACKSTOP_DELAYS_MS, pollSyncs);

  const refreshAllRef = React.useRef(refreshAll);
  React.useEffect(() => {
    refreshAllRef.current = refreshAll;
  }, [refreshAll]);

  React.useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void refreshAllRef.current();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () =>
      document.removeEventListener("visibilitychange", onVisibilityChange);
  }, []);

  const handleCatalogEvents = React.useCallback(
    (events: readonly DomainEvent[] | null) => {
      if (events === null) {
        // What changed is unknown, so the page, every waiting sync and the
        // open history are read again, each once.
        void refreshAll();
        return;
      }
      let read = false;
      let historyTouched = false;
      for (const event of events) {
        const sourceId = eventSourceId(event);
        const settlement = catalogSyncSettlementFromEvent(event);
        if (settlement) {
          const step = catalogSyncEventStep(watchRef.current, settlement);
          setSyncWatch(step.watch);
          if (step.ended) announceEnd(step.ended, settlement);
          read ||= step.read;
          // The history follows the same decision as the page: an end a
          // poll already read is not read again.
          if (step.read && sourceId === historySourceIdRef.current) {
            historyTouched = true;
          }
          continue;
        }
        // Every other change, this page's own included, is read from the
        // server; a read under way absorbs it into at most one more read.
        read = true;
      }
      if (read) refresher.request();
      if (historyTouched) refreshHistory();
    },
    [announceEnd, refreshAll, refreshHistory, refresher, setSyncWatch],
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

  /**
   * A sync this page started, as its mutation answered. The start only
   * changes what the screen shows (the source is marked as syncing); the
   * page is read once, when the sync ends. A sync whose end already came
   * is told as ended and not waited on.
   */
  const track = React.useCallback(
    (source: CatalogSource, started: SyncStartedPayload) => {
      const sync = {
        sourceId: source.id,
        snapshotId: started.snapshotId,
        name: source.name,
      };
      // An answer that arrives after the screen is gone follows nothing.
      const answer = catalogSyncAnswered(
        refresher.isStopped(),
        watchRef.current,
        sync,
      );
      if (answer.kind === "ignored") return;
      setSyncWatch(answer.watch);
      if (answer.kind === "ended") {
        announceEnd(sync, answer.settlement);
        return;
      }
      syncPoller.restart();
      showStatus(t("catalogSources.syncStarted", { name: source.name }));
    },
    [announceEnd, refresher, setSyncWatch, showStatus, syncPoller, t],
  );

  /**
   * Runs a change of this page's own. Live events that arrive meanwhile wait
   * for it, and the page is read once after a change that went through.
   */
  const runOwnChange = React.useCallback(
    async (change: () => Promise<boolean>) => {
      const release = refresher.hold();
      let changed = false;
      try {
        changed = await change();
      } finally {
        release({ read: changed, resetIfInvalid: changed });
      }
    },
    [refresher],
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

  const readEditorAccounts = React.useCallback(
    async (sourceId: string) => {
      const ticket = ++accountReadTicket.current;
      setAccountsLoading(true);
      setAccountsError(null);
      try {
        const result = await client
          .query<{ catalogSource: { accounts: CatalogAccount[] } | null }>(
            catalogSourceAccountsQuery,
            { id: sourceId },
            { requestPolicy: "network-only" },
          )
          .toPromise();
        if (ticket !== accountReadTicket.current) return;
        const accounts = result.data?.catalogSource?.accounts;
        if (result.error || !accounts) {
          setAccountsError(
            t(
              catalogSourceRefusalKey(result.error) ??
                "catalogSources.loadError",
            ),
          );
          return;
        }
        setEditor((current) =>
          current?.draft.id === sourceId
            ? {
                ...current,
                accounts: accounts.map((account, index) =>
                  draftFromAccount(
                    account,
                    t("catalogSources.accounts.defaultName", {
                      number: index + 1,
                    }),
                  ),
                ),
              }
            : current,
        );
      } catch {
        if (ticket === accountReadTicket.current)
          setAccountsError(t("catalogSources.loadError"));
      } finally {
        if (ticket === accountReadTicket.current) setAccountsLoading(false);
      }
    },
    [client, t],
  );

  const closeEditor = React.useCallback(() => {
    accountReadTicket.current += 1;
    setEditor(null);
    setEditorError(null);
    setAccountsLoading(false);
    setAccountsError(null);
    setSourceUnconfirmed(false);
  }, []);

  const startEditor = React.useCallback(
    (draft: CatalogSourceDraft, accounts: CatalogAccountDraft[] = []) => {
      closeEditor();
      setEditor({ draft, baseline: draft, accounts });
    },
    [closeEditor],
  );

  const openCreate = React.useCallback(() => {
    startEditor(emptyCatalogSourceDraft(), [
      newAccountDraft(
        "new-first",
        t("catalogSources.accounts.defaultName", { number: 1 }),
      ),
    ]);
  }, [startEditor, t]);

  const openEdit = React.useCallback(
    (source: CatalogSource) => {
      startEditor(draftFromCatalogSource(source));
      if (source.origin === "URL") void readEditorAccounts(source.id);
    },
    [readEditorAccounts, startEditor],
  );

  const changeDraft = (draft: CatalogSourceDraft) => {
    setEditor((current) => (current ? { ...current, draft } : current));
    if (!sourceUnconfirmed) setEditorError(null);
  };

  const checkAccount = async (accountId: string) => {
    const sourceId = editor?.draft.id;
    if (!sourceId || checking || savingRef.current) return;
    const ticket = accountReadTicket.current;
    setChecking(accountId);
    try {
      await runOwnChange(async () => {
        const result = await client
          .mutation<{
            checkCatalogSourceAccount?: {
              accounts: (Partial<CatalogAccount> & { id: string })[];
            };
          }>(checkCatalogSourceAccountMutation, { sourceId, accountId })
          .toPromise();
        const facts = result.data?.checkCatalogSourceAccount?.accounts.find(
          (account) => account.id === accountId,
        );
        if (ticket === accountReadTicket.current) {
          setEditor((current) =>
            current?.draft.id === sourceId
              ? {
                  ...current,
                  accounts: current.accounts.map((row) =>
                    row.saved?.id !== accountId
                      ? row
                      : {
                          ...row,
                          saved: facts ? { ...row.saved, ...facts } : row.saved,
                          checkErrorKey:
                            !facts || result.error
                              ? (catalogSourceRefusalKey(result.error) ??
                                "catalogSources.loadError")
                              : undefined,
                        },
                  ),
                }
              : current,
          );
        }
        return Boolean(facts);
      });
    } catch {
      if (ticket === accountReadTicket.current)
        setEditorError(t("catalogSources.loadError"));
    } finally {
      setChecking(null);
    }
  };

  const changeAccounts = (
    update: React.SetStateAction<CatalogAccountDraft[]>,
  ) => {
    setEditor((current) => {
      if (!current) return current;
      const accounts =
        typeof update === "function" ? update(current.accounts) : update;
      return { ...current, accounts };
    });
    if (!sourceUnconfirmed) setEditorError(null);
  };

  const handleSave = React.useCallback(async () => {
    if (
      !editor ||
      savingRef.current ||
      sourceUnconfirmed ||
      accountsLoading ||
      accountsError
    )
      return;
    savingRef.current = true;
    setSaving(true);
    setEditorError(null);
    try {
      await runOwnChange(async () => {
        const result = await saveCatalogSourceEditor(client, editor);
        if (
          result.errorKey ||
          result.editor.accounts.some((row) => row.errorKey)
        ) {
          setEditor(result.editor);
          setSourceUnconfirmed(result.sourceUnconfirmed);
          setEditorError(result.errorKey ? t(result.errorKey) : null);
          return result.changed || result.sourceUnconfirmed;
        }
        closeEditor();
        if (result.changed) {
          showStatus(
            t(
              editor.draft.id === null
                ? "catalogSources.created"
                : "catalogSources.saved",
              {
                name: result.editor.draft.name,
              },
            ),
            { level: "SUCCESS" },
          );
        }
        return result.changed;
      });
    } catch {
      setEditorError(t("catalogSources.saveError"));
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }, [
    accountsError,
    accountsLoading,
    client,
    closeEditor,
    editor,
    runOwnChange,
    showStatus,
    sourceUnconfirmed,
    t,
  ]);

  const confirmArchiveToggle = React.useCallback(async () => {
    const source = pendingArchive;
    if (!source) return;
    const unarchiving = source.archivedAt !== null;
    setArchiving(true);
    try {
      await runOwnChange(async () => {
        const result = unarchiving
          ? await client
              .mutation<{ unarchiveCatalogSource?: SavedCatalogSource | null }>(
                unarchiveCatalogSourceMutation,
                { id: source.id },
              )
              .toPromise()
          : await client
              .mutation<{ archiveCatalogSource?: SavedCatalogSource | null }>(
                archiveCatalogSourceMutation,
                { id: source.id },
              )
              .toPromise();
        const data = result.data as
          | {
              unarchiveCatalogSource?: SavedCatalogSource | null;
              archiveCatalogSource?: SavedCatalogSource | null;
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
          return false;
        }
        if (!unarchiving) {
          // Archiving fails the sync it interrupts, which the archive
          // message already explains; nothing is left to wait on.
          setSyncWatch(forgetCatalogSync(watchRef.current, source.id));
        }
        showStatus(
          unarchiving
            ? t("catalogSources.unarchivedStatus", { name: saved.name })
            : t("catalogSources.archivedStatus", { name: saved.name }),
          { level: "SUCCESS" },
        );
        setPendingArchive(null);
        return true;
      });
    } catch {
      showStatus(t("catalogSources.archiveError"), { level: "ERROR" });
    } finally {
      setArchiving(false);
    }
  }, [client, pendingArchive, runOwnChange, setSyncWatch, showStatus, t]);

  const handleIncludeArchivedChange = React.useCallback((next: boolean) => {
    setIncludeArchived(next);
    setPaging(firstCatalogPage());
  }, []);

  const handleRetry = React.useCallback(() => {
    // A stale cursor cannot be read again, so a retry starts from page one.
    if (pageNumber > 1) {
      setPaging(firstCatalogPage());
    } else {
      refresher.request();
    }
  }, [pageNumber, refresher]);

  const nextCursor = load.page?.nextCursor ?? null;
  const syncingIds = React.useMemo(
    () => new Set(watch.bySource.keys()),
    [watch],
  );
  const archiveTarget = pendingArchive;
  const unarchivingTarget = archiveTarget?.archivedAt != null;

  return (
    <>
      <CatalogSourcesSection
        load={load}
        pageNumber={pageNumber}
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
        now={now}
        onCreate={openCreate}
        onEdit={openEdit}
        onArchiveToggle={setPendingArchive}
        onSync={(source) => void handleSync(source)}
        onUpload={handleUploadRequest}
        onShowHistory={setHistorySource}
        onShowComparison={setComparisonSource}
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
        draft={editor?.draft ?? null}
        accounts={
          accountsLoading || accountsError ? null : (editor?.accounts ?? null)
        }
        accountsError={accountsError}
        dirty={Boolean(
          editor &&
          (sourceSettingsChanged(editor) ||
            editor.accounts.some(
              (row) =>
                !accountDraftBlank(row) &&
                accountChange(row).kind !== "unchanged",
            )),
        )}
        saving={saving}
        saveBlocked={sourceUnconfirmed}
        error={editorError}
        onChange={changeDraft}
        onAccountsChange={changeAccounts}
        checking={checking}
        onCheck={checkAccount}
        onRetryAccounts={() => {
          if (editor?.draft.id) void readEditorAccounts(editor.draft.id);
        }}
        onSubmit={() => void handleSave()}
        onClose={closeEditor}
      />
      <CatalogSourceSnapshotsDialog
        source={historySource}
        snapshots={history}
        onClose={() => setHistorySource(null)}
      />
      <CatalogComparisonDialog
        source={comparisonSource}
        onClose={() => setComparisonSource(null)}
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
