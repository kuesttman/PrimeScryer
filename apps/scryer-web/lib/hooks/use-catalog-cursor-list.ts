import * as React from "react";

import { useTranslate } from "@/lib/context/translate-context";
import {
  type CatalogCursorListState,
  type CatalogCursorRead,
  type CatalogCursorWatch,
  createCatalogCursorList,
} from "@/lib/utils/catalog-cursor-list";
import {
  type CatalogPageReleaseOptions,
  documentHidden,
} from "@/lib/utils/catalog-page-refresher";
import { catalogSourceErrorMessage } from "@/lib/utils/catalog-source-error-message";
import type { CatalogPage } from "@/lib/utils/catalog-sources";

export type { CatalogCursorRead } from "@/lib/utils/catalog-cursor-list";

export type CatalogCursorListOptions<TPage> = {
  /**
   * What the list shows, such as the source and the verdict. A new key
   * starts from the first page and shows nothing of the last one.
   */
  listKey: string;
  /**
   * Reads the page at `cursor`; the first page has none. `isCurrent` says
   * whether the read still counts before each request after the first.
   */
  read: (
    cursor: string | null,
    isCurrent: () => boolean,
  ) => Promise<CatalogCursorRead<TPage>>;
  /** Translation key of the message for a failure without a reason. */
  errorKey: string;
  /** Work under way the page shows that can end without a live event. */
  watch?: CatalogCursorWatch<TPage>;
};

/**
 * One page at a time of a list the server pages with cursors, for the
 * comparison screens of a catalog source (`createCatalogCursorList`). A tab
 * shown again reads the page once.
 */
export function useCatalogCursorList<
  TItem,
  TPage extends CatalogPage<TItem> = CatalogPage<TItem>,
>({
  listKey,
  read,
  errorKey,
  watch,
}: CatalogCursorListOptions<TPage>): CatalogCursorList<TItem, TPage> {
  const t = useTranslate();
  // Each read calls the latest `read` and message the list rendered with.
  const [latest] = React.useState(() => ({
    read: (
      _cursor: string | null,
      _isCurrent: () => boolean,
    ): Promise<CatalogCursorRead<TPage>> =>
      Promise.resolve({ page: null, error: null }),
    describe: (_error: unknown): string => "",
  }));
  const create = () =>
    createCatalogCursorList<TPage>({
      read: (cursor, isCurrent) => latest.read(cursor, isCurrent),
      describeError: (error) => latest.describe(error),
      isHidden: documentHidden,
      watch,
    });
  const [entry, setEntry] = React.useState(() => ({
    key: listKey,
    list: create(),
  }));
  let list = entry.list;
  // Another list starts from its first page and shows nothing of the last.
  if (entry.key !== listKey) {
    const next = { key: listKey, list: create() };
    setEntry(next);
    list = next.list;
  }

  const state: CatalogCursorListState<TPage> = React.useSyncExternalStore(
    list.subscribe,
    list.getState,
    list.getState,
  );

  // Declared before the effect that starts the first read, so that read
  // already goes through them.
  React.useEffect(() => {
    latest.read = read;
    latest.describe = (error) =>
      catalogSourceErrorMessage(error, t, t(errorKey));
  }, [errorKey, latest, read, t]);

  // Nothing is read once the list is gone.
  React.useEffect(() => {
    list.start();
    return () => list.stop();
  }, [list]);

  React.useEffect(() => {
    if (typeof document === "undefined") return;
    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") list.shown();
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () =>
      document.removeEventListener("visibilitychange", onVisibilityChange);
  }, [list]);

  return {
    load: state,
    pageNumber: state.pageNumber,
    request: list.request,
    hold: list.hold,
    goNext: list.goNext,
    goPrevious: list.goPrevious,
    restart: list.restart,
  };
}

export type CatalogCursorList<TItem, TPage extends CatalogPage<TItem>> = {
  load: CatalogCursorListState<TPage>;
  pageNumber: number;
  /** Asks for one more read of the page shown, as after a live event. */
  request: () => void;
  /**
   * Holds reads back while a change of the screen's own runs; the release
   * reads the page once when the change went through.
   */
  hold: () => (options?: CatalogPageReleaseOptions) => void;
  goNext: () => void;
  goPrevious: () => void;
  /** Reads again from the first page, for a failed or stale read. */
  restart: () => void;
};
