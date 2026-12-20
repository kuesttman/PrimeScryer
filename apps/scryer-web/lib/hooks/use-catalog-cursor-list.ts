import * as React from "react";

import { useTranslate } from "@/lib/context/translate-context";
import {
  type CatalogPageReleaseOptions,
  createCatalogPageRefresher,
  documentHidden,
} from "@/lib/utils/catalog-page-refresher";
import {
  catalogComparisonCursorRefused,
  catalogSourceErrorMessage,
} from "@/lib/utils/catalog-source-error-message";
import {
  type CatalogListLoad,
  type CatalogPage,
  catalogPageNumber,
  currentCatalogCursor,
  firstCatalogPage,
  nextCatalogPage,
  previousCatalogPage,
} from "@/lib/utils/catalog-sources";

/** What reading one page answered: the page, or the error it failed with. */
export type CatalogCursorRead<TPage> = {
  page: TPage | null;
  error: unknown;
};

export type CatalogCursorListOptions<TPage> = {
  /**
   * What the list shows, such as the source and the verdict. A new key
   * starts from the first page and shows nothing of the last one.
   */
  listKey: string;
  /** Reads the page at `cursor`; the first page has none. */
  read: (cursor: string | null) => Promise<CatalogCursorRead<TPage>>;
  /** Translation key of the message for a failure without a reason. */
  errorKey: string;
};

/**
 * One page at a time of a list the server pages with cursors, for the
 * comparison screens of a catalog source.
 *
 * Reads go through the refresher the source list uses: one at a time, asks
 * made while one runs join one read after it, and nothing is read while the
 * tab is hidden; what was asked for meanwhile is read once when it is shown
 * again. A cursor the server refuses, as after a new comparison round,
 * starts the list over from its first page.
 */
export function useCatalogCursorList<
  TItem,
  TPage extends CatalogPage<TItem> = CatalogPage<TItem>,
>({
  listKey,
  read,
  errorKey,
}: CatalogCursorListOptions<TPage>): CatalogCursorList<TItem, TPage> {
  const t = useTranslate();
  const [paging, setPaging] = React.useState(firstCatalogPage);
  const [load, setLoad] = React.useState<
    CatalogListLoad<TItem> & { page: TPage | null }
  >({ loading: true, error: null, page: null });
  const [shownKey, setShownKey] = React.useState(listKey);
  const [retryVersion, setRetryVersion] = React.useState(0);
  const readTicket = React.useRef(0);

  // Another list starts from its first page and shows nothing of the last.
  if (shownKey !== listKey) {
    setShownKey(listKey);
    setPaging(firstCatalogPage());
    setLoad({ loading: true, error: null, page: null });
  }

  const cursor = currentCatalogCursor(paging);
  const pageNumber = catalogPageNumber(paging);
  const paramsRef = React.useRef({ cursor, pageNumber });
  const readRef = React.useRef(read);
  React.useEffect(() => {
    readRef.current = read;
  }, [read]);

  const readPage = React.useCallback(async () => {
    const ticket = ++readTicket.current;
    const params = paramsRef.current;
    setLoad((current) => ({ ...current, loading: true }));
    let answer: CatalogCursorRead<TPage>;
    try {
      answer = await readRef.current(params.cursor);
    } catch (error) {
      answer = { page: null, error };
    }
    if (ticket !== readTicket.current) return;
    if (params.pageNumber > 1 && catalogComparisonCursorRefused(answer.error)) {
      setPaging(firstCatalogPage());
      return;
    }
    if (answer.error || !answer.page) {
      setLoad((current) => ({
        loading: false,
        error: catalogSourceErrorMessage(answer.error, t, t(errorKey)),
        page: current.page,
      }));
      return;
    }
    setLoad({ loading: false, error: null, page: answer.page });
  }, [errorKey, t]);

  // The refresher lives as long as the list; each read calls the latest
  // `readPage`.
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
    latest.read = readPage;
  }, [latest, readPage]);

  // Nothing is read once the list is gone. Declared before the first read,
  // so a list mounted again reads.
  React.useEffect(() => {
    refresher.start();
    return () => {
      refresher.stop();
      readTicket.current += 1;
    };
  }, [refresher]);

  React.useEffect(() => {
    paramsRef.current = { cursor, pageNumber };
    refresher.restart();
  }, [cursor, listKey, pageNumber, refresher, retryVersion]);

  // A tab shown again reads once what was asked for while it was hidden.
  React.useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") refresher.resume();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () =>
      document.removeEventListener("visibilitychange", onVisibilityChange);
  }, [refresher]);

  const nextCursor = load.page?.nextCursor ?? null;
  return {
    load,
    pageNumber,
    /** Asks for one more read of the page shown, as after a live event. */
    request: React.useCallback(() => refresher.request(), [refresher]),
    /**
     * Holds reads back while a change of the screen's own runs; the release
     * reads the page once when the change went through.
     */
    hold: React.useCallback(() => refresher.hold(), [refresher]),
    goNext: React.useCallback(
      () => setPaging((current) => nextCatalogPage(current, nextCursor)),
      [nextCursor],
    ),
    goPrevious: React.useCallback(
      () => setPaging((current) => previousCatalogPage(current)),
      [],
    ),
    /** Reads again from the first page, for a failed or stale read. */
    restart: React.useCallback(() => {
      setPaging(firstCatalogPage());
      setRetryVersion((current) => current + 1);
    }, []),
  };
}

export type CatalogCursorList<TItem, TPage extends CatalogPage<TItem>> = {
  load: CatalogListLoad<TItem> & { page: TPage | null };
  pageNumber: number;
  request: () => void;
  hold: () => (options?: CatalogPageReleaseOptions) => void;
  goNext: () => void;
  goPrevious: () => void;
  restart: () => void;
};
