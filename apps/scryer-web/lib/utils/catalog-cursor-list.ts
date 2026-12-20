import {
  type CatalogPageReleaseOptions,
  type CatalogProbeClock,
  createCatalogPageRefresher,
  defaultProbeClock,
} from "./catalog-page-refresher.ts";
import { catalogComparisonCursorRefused } from "./catalog-source-error-message.ts";
import {
  type CatalogPage,
  type CatalogPaging,
  catalogPageNumber,
  currentCatalogCursor,
  firstCatalogPage,
  nextCatalogPage,
  previousCatalogPage,
} from "./catalog-sources.ts";

/** What reading one page answered: the page, or the error it failed with. */
export type CatalogCursorRead<TPage> = {
  page: TPage | null;
  error: unknown;
  /**
   * The read stopped before its last request because it no longer counted,
   * as when the tab was hidden meanwhile. The list shows nothing of it and
   * reads again once the tab is shown.
   */
  superseded?: boolean;
};

/** What a list shows: the page last read, the read under way, its error. */
export type CatalogCursorListState<TPage> = {
  loading: boolean;
  error: string | null;
  page: TPage | null;
  pageNumber: number;
};

/**
 * Work the page shows as under way that can end without a live event, as a
 * comparison round that fails. While the page read last shows it, the list
 * reads again after each delay, one read per delay; once the delays run out
 * it reads only when asked.
 */
export type CatalogCursorWatch<TPage> = {
  active: (page: TPage) => boolean;
  delaysMs: readonly number[];
};

export type CatalogCursorListOptions<TPage> = {
  /**
   * Reads the page at `cursor`; the first page has none. A read made of
   * several requests asks `isCurrent` before each one after the first, and
   * stops as superseded when the list was stopped, moved on, or hidden.
   */
  read: (
    cursor: string | null,
    isCurrent: () => boolean,
  ) => Promise<CatalogCursorRead<TPage>>;
  /** The message for a failed read. */
  describeError: (error: unknown) => string;
  isHidden: () => boolean;
  watch?: CatalogCursorWatch<TPage>;
  clock?: CatalogProbeClock;
};

export type CatalogCursorList<TPage> = {
  /** The state; the same object until it changes. */
  getState: () => CatalogCursorListState<TPage>;
  subscribe: (listener: () => void) => () => void;
  /** Reads the page shown, as when the list mounts. */
  start: () => void;
  /** Reads nothing more and ignores the end of a read under way. */
  stop: () => void;
  /** Asks for one more read of the page shown, as after a live event. */
  request: () => void;
  /**
   * Holds reads back while a change of the screen's own runs; the release
   * reads the page once when the change went through.
   */
  hold: () => (options?: CatalogPageReleaseOptions) => void;
  /**
   * The tab was shown again: reads the page once, whether or not anything
   * was asked for while it was hidden, since nothing told the list what
   * changed meanwhile.
   */
  shown: () => void;
  goNext: () => void;
  goPrevious: () => void;
  /** Reads again from the first page, for a failed or stale read. */
  restart: () => void;
};

/**
 * One page at a time of a list the server pages with cursors, for the
 * comparison screens of a catalog source.
 *
 * Reads go through the refresher the source list uses: one at a time, asks
 * made while one runs join one read after it, and nothing is read while the
 * tab is hidden. A cursor the server refuses, as after a new comparison
 * round, starts the list over from its first page.
 */
export function createCatalogCursorList<TPage extends CatalogPage<unknown>>({
  read,
  describeError,
  isHidden,
  watch,
  clock = defaultProbeClock,
}: CatalogCursorListOptions<TPage>): CatalogCursorList<TPage> {
  let paging: CatalogPaging = firstCatalogPage();
  let state: CatalogCursorListState<TPage> = {
    loading: true,
    error: null,
    page: null,
    pageNumber: 1,
  };
  const listeners = new Set<() => void>();
  let ticket = 0;
  let watchTimer: unknown = null;
  // Follow-up reads spent while the work under way still shows.
  let watchReads = 0;

  const update = (next: Partial<CatalogCursorListState<TPage>>) => {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  };

  const clearWatch = () => {
    if (watchTimer === null) return;
    clock.clearTimeout(watchTimer);
    watchTimer = null;
  };

  const armWatch = (page: TPage | null) => {
    clearWatch();
    if (!watch || page === null || !watch.active(page)) {
      watchReads = 0;
      return;
    }
    const delay = watch.delaysMs[watchReads];
    if (delay === undefined) return;
    watchTimer = clock.setTimeout(() => {
      watchTimer = null;
      // A hidden tab spends nothing: the read its return makes arms the
      // watch again.
      if (isHidden()) return;
      watchReads += 1;
      refresher.request();
    }, delay);
  };

  const readPage = async () => {
    const mine = ++ticket;
    const cursor = currentCatalogCursor(paging);
    const pageNumber = catalogPageNumber(paging);
    clearWatch();
    update({ loading: true });
    let answer: CatalogCursorRead<TPage>;
    try {
      answer = await read(cursor, () => mine === ticket && !isHidden());
    } catch (error) {
      answer = { page: null, error };
    }
    if (mine !== ticket) return;
    if (answer.superseded) {
      // Hidden meanwhile: the return reads the page again.
      update({ loading: false });
      refresher.request();
      return;
    }
    if (pageNumber > 1 && catalogComparisonCursorRefused(answer.error)) {
      paging = firstCatalogPage();
      update({ pageNumber: 1 });
      refresher.restart();
      return;
    }
    if (answer.error || !answer.page) {
      // The page shown stays, so the watch keeps going from it.
      update({ loading: false, error: describeError(answer.error) });
      armWatch(state.page);
      return;
    }
    update({ loading: false, error: null, page: answer.page });
    armWatch(answer.page);
  };

  const refresher = createCatalogPageRefresher({
    read: () => readPage(),
    isHidden,
  });

  const goTo = (next: CatalogPaging) => {
    if (next === paging) return;
    paging = next;
    update({ pageNumber: catalogPageNumber(paging) });
    refresher.restart();
  };

  return {
    getState: () => state,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    start() {
      refresher.start();
      refresher.restart();
    },
    stop() {
      refresher.stop();
      ticket += 1;
      clearWatch();
    },
    request: () => refresher.request(),
    hold: () => refresher.hold(),
    shown: () => refresher.request(),
    goNext: () => goTo(nextCatalogPage(paging, state.page?.nextCursor ?? null)),
    goPrevious: () => goTo(previousCatalogPage(paging)),
    restart() {
      paging = firstCatalogPage();
      watchReads = 0;
      update({ pageNumber: 1 });
      refresher.restart();
    },
  };
}
