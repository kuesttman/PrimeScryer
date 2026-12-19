import * as React from "react";
import { useClient } from "urql";

import { useTranslate } from "@/lib/context/translate-context";
import { catalogSourceSnapshotsQuery } from "@/lib/graphql/catalog-sources";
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

  React.useEffect(() => {
    if (sourceId === null) return;
    const ticket = ++readTicket.current;
    setLoad((current) => ({ ...current, loading: true }));
    void client
      .query<{
        catalogSourceSnapshots?: CatalogPage<CatalogSnapshot> | null;
      }>(
        catalogSourceSnapshotsQuery,
        { sourceId, limit: CATALOG_SNAPSHOT_PAGE_SIZE, cursor },
        { requestPolicy: "network-only" },
      )
      .toPromise()
      .then((result) => {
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
      });
  }, [client, cursor, refreshVersion, retryVersion, sourceId, t]);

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
