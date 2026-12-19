/**
 * When Settings > Catalog sources reads its page again.
 *
 * The page is the server's: after a change of its own, after a live event
 * and when the tab is shown again, the screen reads the page it shows once
 * more instead of patching rows itself. These rules keep those reads few:
 *
 * - One read at a time. Whatever asks for a read while one is under way
 *   joins a single read after it, which starts after the request, so a
 *   change from another session is never lost.
 * - While a change of the page's own is in flight, asked-for reads wait for
 *   it, and the one read after the change covers them all.
 * - While the tab is hidden nothing is read; showing it again reads once.
 * - Once stopped, as when the screen goes away, nothing is read at all.
 */

export type CatalogPageReadRequest = {
  /**
   * The read follows a change of the page's own, so a page beyond the first
   * that comes back empty is left for the first one.
   */
  resetIfInvalid: boolean;
};

export type CatalogPageRefresherOptions = {
  read: (request: CatalogPageReadRequest) => Promise<unknown>;
  isHidden: () => boolean;
};

export type CatalogPageReleaseOptions = {
  /** The held work changed something, so read the page once after it. */
  read?: boolean;
  resetIfInvalid?: boolean;
};

export type CatalogPageRefresher = {
  /** Read now for a new page or filter; a read under way no longer counts. */
  restart: () => void;
  /** Ask for one more read of the page shown. */
  request: () => void;
  /** Hold reads back until the returned release is called. */
  hold: () => (options?: CatalogPageReleaseOptions) => void;
  /** Read what was asked for while the tab was hidden. */
  resume: () => void;
  /** Allow reads again, as when the screen mounts. */
  start: () => void;
  /** Read nothing more, and ignore the end of a read under way. */
  stop: () => void;
  /** Whether it was stopped, as when the screen is gone. */
  isStopped: () => boolean;
};

export function createCatalogPageRefresher({
  read,
  isHidden,
}: CatalogPageRefresherOptions): CatalogPageRefresher {
  // A restart moves the generation on, so the end of an earlier read never
  // starts another one.
  let generation = 0;
  let reading = false;
  let wanted = false;
  let resetIfInvalid = false;
  let holds = 0;
  let stopped = false;

  const pump = () => {
    if (stopped || reading || holds > 0 || !wanted || isHidden()) return;
    wanted = false;
    const request = { resetIfInvalid };
    resetIfInvalid = false;
    reading = true;
    const forGeneration = generation;
    let pending: Promise<unknown>;
    try {
      pending = Promise.resolve(read(request));
    } catch {
      pending = Promise.resolve();
    }
    void pending
      .catch(() => undefined)
      .then(() => {
        if (forGeneration !== generation) return;
        reading = false;
        pump();
      });
  };

  return {
    restart() {
      generation += 1;
      reading = false;
      wanted = true;
      resetIfInvalid = false;
      pump();
    },
    request() {
      wanted = true;
      pump();
    },
    hold() {
      holds += 1;
      let released = false;
      return (options) => {
        if (released) return;
        released = true;
        holds -= 1;
        if (options?.read) {
          wanted = true;
          resetIfInvalid ||= options.resetIfInvalid === true;
        }
        pump();
      };
    },
    resume() {
      pump();
    },
    start() {
      stopped = false;
    },
    stop() {
      stopped = true;
      generation += 1;
      reading = false;
      wanted = false;
      resetIfInvalid = false;
    },
    isStopped: () => stopped,
  };
}

/** Whether the page is hidden, as the refreshers of the screen read it. */
export function documentHidden(): boolean {
  return (
    typeof document !== "undefined" && document.visibilityState === "hidden"
  );
}

/** What a probe of the syncs a screen waits on found. */
export type CatalogProbeResult = {
  /** A sync ended, so the page has to be read. */
  read: boolean;
  /** A sync of the source whose history is open ended. */
  historyTouched: boolean;
};

export type CatalogRefreshCycleOptions = {
  page: CatalogPageRefresher;
  /** Takes the asks for one more read of the open history. */
  history: CatalogPageRefresher;
  probe: () => Promise<CatalogProbeResult>;
  /**
   * Read the page and the history whatever the probe finds: for a feed that
   * lost track of what changed, and for a tab shown again.
   */
  everything: boolean;
};

/**
 * One refresh cycle: probe the waiting syncs, then read the page and the
 * history at most once each, when the probe closes. Both are held while it
 * runs, so asks made meanwhile, from the feed or from another cycle sharing
 * the same probe, join those reads. A stopped screen runs no cycle.
 * Resolves whether the cycle ran.
 */
export async function runCatalogRefreshCycle({
  page,
  history,
  probe,
  everything,
}: CatalogRefreshCycleOptions): Promise<boolean> {
  if (page.isStopped()) return false;
  const releasePage = page.hold();
  const releaseHistory = history.hold();
  let found: CatalogProbeResult = { read: false, historyTouched: false };
  try {
    found = await probe();
  } finally {
    releasePage({ read: everything || found.read });
    releaseHistory({ read: everything || found.historyTouched });
  }
  return true;
}
