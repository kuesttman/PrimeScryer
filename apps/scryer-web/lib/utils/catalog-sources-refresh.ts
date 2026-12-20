import {
  type CatalogPageRefresher,
  type CatalogProbeResult,
  runCatalogRefreshCycle,
} from "./catalog-page-refresher.ts";

export type CatalogSourcesRefreshOptions = {
  /** The refresher whose read runs the source list's query. */
  page: CatalogPageRefresher;
  /**
   * The refresher whose read runs the open history's query. Every ask for
   * the history goes to it directly and every cycle holds it, so no ask can
   * reach the query around a cycle's hold.
   */
  history: CatalogPageRefresher;
  /** The probe of the waiting syncs every cycle shares. */
  probe: () => Promise<CatalogProbeResult>;
  isHidden: () => boolean;
};

export type CatalogSourcesRefresh = {
  /**
   * The backstop poll: probes the waiting syncs and reads the page and the
   * open history once when one ended. Resolves whether the cycle ran.
   */
  poll: () => Promise<boolean>;
  /**
   * Brings the page, the waiting syncs and the open history up to date,
   * each read once when the probe closes: for a feed that lost track of
   * what changed, and for a tab shown again. A hidden tab reads nothing;
   * its return reads once.
   */
  refreshAll: () => Promise<void>;
  /** Asks the open history for one more read. */
  refreshHistory: () => void;
};

/**
 * How Settings > Catalog sources wires its reads: the page, the open history
 * and the refresh cycles that probe the syncs it waits on. The screen uses
 * this wiring as it is, so the tests that drive it drive the screen's.
 */
export function createCatalogSourcesRefresh({
  page,
  history,
  probe,
  isHidden,
}: CatalogSourcesRefreshOptions): CatalogSourcesRefresh {
  const cycle = (everything: boolean) =>
    runCatalogRefreshCycle({ page, history, probe, everything });
  return {
    poll: () => cycle(false),
    async refreshAll() {
      if (isHidden()) {
        page.request();
        return;
      }
      await cycle(true);
    },
    refreshHistory: () => history.request(),
  };
}
