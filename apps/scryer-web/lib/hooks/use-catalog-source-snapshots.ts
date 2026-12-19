import * as React from "react";
import { useClient } from "urql";

import { useTranslate } from "@/lib/context/translate-context";
import { catalogSourceSnapshotsQuery } from "@/lib/graphql/catalog-sources";
import {
  createCatalogPageRefresher,
  documentHidden,
} from "@/lib/utils/catalog-page-refresher";
import { catalogSourceErrorMessage } from "@/lib/utils/catalog-source-error-message";
import {
  CATALOG_SNAPSHOT_PAGE_SIZE,
  type CatalogListLoad,
  type CatalogPage,
  type CatalogSnapshot,
  catalogPageNumber,
  currentCatalogCursor,
  firstCatalogPage,
  nextCatalogPage,
  previousCatalogPage,
} from "@/lib/utils/catalog-sources";

/**
 * One source's snapshots, newest first, a page at a time. `refreshVersion`
 * moving on reads the page shown again, for a sync that ended meanwhile.
 * Nothing is read while `sourceId` is null.
 *
 * Reads go through the same refresher as the source list: one at a time,
 * asks made while one runs join one read after it, and whether the tab is
 * hidden is checked when the query is about to start. Asks made while it is
 * hidden wait, and showing the tab again reads once.
 */
export function useCatalogSourceSnapshots(
  sourceId: string | null,
  refreshVersion: number,
) {
  const client = useClient();
  const t = useTranslate();
  const [paging, setPaging] = React.useState(firstCatalogPage);
  const [load, setLoad] = React.useState<CatalogListLoad<CatalogSnapshot>>({
    loading: false,
    error: null,
    page: null,
  });
  const [shownSourceId, setShownSourceId] = React.useState(sourceId);
  const [retryVersion, setRetryVersion] = React.useState(0);
  const readTicket = React.useRef(0);

  // Another source starts from its first page and shows nothing of the last.
  if (shownSourceId !== sourceId) {
    setShownSourceId(sourceId);
    setPaging(firstCatalogPage());
    setLoad({ loading: false, error: null, page: null });
  }

  const cursor = currentCatalogCursor(paging);
  const paramsRef = React.useRef({ sourceId, cursor });

  const readHistory = React.useCallback(async () => {
    const { sourceId: readSourceId, cursor: readCursor } = paramsRef.current;
    if (readSourceId === null) return;
    const ticket = ++readTicket.current;
    setLoad((current) => ({ ...current, loading: true }));
    const result = await client
      .query<{
        catalogSourceSnapshots?: CatalogPage<CatalogSnapshot> | null;
      }>(
        catalogSourceSnapshotsQuery,
        {
          sourceId: readSourceId,
          limit: CATALOG_SNAPSHOT_PAGE_SIZE,
          cursor: readCursor,
        },
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (ticket !== readTicket.current) return;
    const page = result.data?.catalogSourceSnapshots;
    if (result.error || !page) {
      setLoad((current) => ({
        loading: false,
        error: catalogSourceErrorMessage(
          result.error,
          t,
          t("catalogSources.historyLoadError"),
        ),
        page: current.page,
      }));
      return;
    }
    setLoad({ loading: false, error: null, page });
  }, [client, t]);

  // The refresher lives as long as the hook; each read calls the latest
  // `readHistory`.
  const [{ latest, refresher }] = React.useState(() => {
    const latest: { read: () => Promise<unknown> } = {
      read: () => Promise.resolve(),
    };
    return {
      latest,
      refresher: createCatalogPageRefresher({
        read: () => latest.read(),
        isHidden: documentHidden,
      }),
    };
  });
  React.useEffect(() => {
    latest.read = readHistory;
  }, [latest, readHistory]);

  // Nothing is read once the screen is gone.
  React.useEffect(() => {
    refresher.start();
    return () => refresher.stop();
  }, [refresher]);

  React.useEffect(() => {
    paramsRef.current = { sourceId, cursor };
    if (sourceId !== null) {
      refresher.restart();
    } else {
      // A closed history keeps nothing a read under way brings back.
      readTicket.current += 1;
    }
  }, [cursor, refresher, retryVersion, sourceId]);

  // A newer `refreshVersion` asks for one more read; the first render's
  // version is already covered by the read above.
  const seenVersionRef = React.useRef(refreshVersion);
  React.useEffect(() => {
    if (seenVersionRef.current === refreshVersion) return;
    seenVersionRef.current = refreshVersion;
    if (paramsRef.current.sourceId !== null) refresher.request();
  }, [refreshVersion, refresher]);

  // Showing the tab again reads the open history once, with whatever was
  // asked for while it was hidden.
  React.useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibilityChange = () => {
      if (
        document.visibilityState === "visible" &&
        paramsRef.current.sourceId !== null
      ) {
        refresher.request();
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () =>
      document.removeEventListener("visibilitychange", onVisibilityChange);
  }, [refresher]);

  const nextCursor = load.page?.nextCursor ?? null;
  return {
    load,
    pageNumber: catalogPageNumber(paging),
    goNext: React.useCallback(
      () => setPaging((current) => nextCatalogPage(current, nextCursor)),
      [nextCursor],
    ),
    goPrevious: React.useCallback(
      () => setPaging((current) => previousCatalogPage(current)),
      [],
    ),
    /** Read again from the first page, for a failed or stale read. */
    restart: React.useCallback(() => {
      setPaging(firstCatalogPage());
      setRetryVersion((current) => current + 1);
    }, []),
  };
}
