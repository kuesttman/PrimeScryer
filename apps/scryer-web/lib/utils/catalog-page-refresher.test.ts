import assert from "node:assert/strict";
import test from "node:test";

import { createBackoffPoller } from "./backoff-poller.ts";
import {
  type CatalogPageReadRequest,
  type CatalogProbeResult,
  createCatalogPageRefresher,
  createSharedCatalogProbe,
  runCatalogRefreshCycle,
} from "./catalog-page-refresher.ts";
import {
  EMPTY_CATALOG_SYNC_WATCH,
  catalogSyncAnswered,
} from "./catalog-sources.ts";

/** A page read the test finishes by hand. */
type Read = { request: CatalogPageReadRequest; finish: () => void };

function harness(options?: { hidden?: boolean }) {
  const reads: Read[] = [];
  const state = { hidden: options?.hidden ?? false };
  const refresher = createCatalogPageRefresher({
    read: (request) =>
      new Promise<void>((resolve) => {
        reads.push({ request, finish: resolve });
      }),
    isHidden: () => state.hidden,
  });
  return { reads, state, refresher };
}

/** Lets every promise callback of the finished reads run. */
function settle(): Promise<void> {
  return new Promise((resolve) => setImmediate(resolve));
}

test("events during a read join one read after it, so another session's change is not lost", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  assert.equal(reads.length, 1);

  // Three events from other sessions arrive while the first read runs.
  refresher.request();
  refresher.request();
  refresher.request();
  assert.equal(reads.length, 1);

  reads[0].finish();
  await settle();
  assert.equal(reads.length, 2, "the events are read after the first read");

  reads[1].finish();
  await settle();
  assert.equal(reads.length, 2, "and only once");
});

test("a change of the page's own reads the page once, also when its event comes first", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  reads[0].finish();
  await settle();

  const release = refresher.hold();
  // The live event of the change arrives before the mutation answers.
  refresher.request();
  assert.equal(reads.length, 1, "nothing is read while the change runs");
  release({ read: true, resetIfInvalid: true });
  assert.equal(reads.length, 2);
  assert.deepEqual(reads[1].request, { resetIfInvalid: true });

  reads[1].finish();
  await settle();
  assert.equal(reads.length, 2, "the change does not read again");
});

test("a change made while a read runs reads once after it, not twice", async () => {
  const { reads, refresher } = harness();
  refresher.restart();

  const release = refresher.hold();
  release({ read: true, resetIfInvalid: true });
  assert.equal(reads.length, 1);

  reads[0].finish();
  await settle();
  assert.equal(reads.length, 2);
  assert.equal(reads[1].request.resetIfInvalid, true);

  reads[1].finish();
  await settle();
  assert.equal(reads.length, 2);
});

test("a change that fails reads nothing of its own, but still lets waiting events through", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  reads[0].finish();
  await settle();

  const failed = refresher.hold();
  failed();
  assert.equal(reads.length, 1);

  const held = refresher.hold();
  refresher.request();
  held();
  assert.equal(reads.length, 2);
  assert.equal(reads[1].request.resetIfInvalid, false);
});

test("reads wait for every hold, then run once", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  reads[0].finish();
  await settle();

  const first = refresher.hold();
  const second = refresher.hold();
  first({ read: true });
  assert.equal(reads.length, 1);
  second({ read: true });
  assert.equal(reads.length, 2);
  second({ read: true });
  assert.equal(reads.length, 2, "a release counts once");
});

test("a hidden tab reads nothing, and showing it again reads once", async () => {
  const { reads, state, refresher } = harness({ hidden: true });
  refresher.restart();
  refresher.request();
  refresher.request();
  assert.equal(reads.length, 0);

  state.hidden = false;
  refresher.resume();
  assert.equal(reads.length, 1);
  refresher.resume();
  assert.equal(reads.length, 1);
});

test("a read that finishes while the tab is hidden leaves the next one for its return", async () => {
  const { reads, state, refresher } = harness();
  refresher.restart();
  refresher.request();
  state.hidden = true;
  reads[0].finish();
  await settle();
  assert.equal(reads.length, 1);

  state.hidden = false;
  refresher.resume();
  assert.equal(reads.length, 2);
});

test("a new page reads at once, and the end of the old read starts nothing", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  refresher.restart();
  assert.equal(reads.length, 2);

  reads[0].finish();
  await settle();
  assert.equal(reads.length, 2);
  reads[1].finish();
  await settle();
  assert.equal(reads.length, 2);
});

test("a failed read does not stop later ones", async () => {
  const reads: number[] = [];
  const refresher = createCatalogPageRefresher({
    read: () => {
      reads.push(reads.length);
      return reads.length === 1
        ? Promise.reject(new Error("offline"))
        : Promise.resolve();
    },
    isHidden: () => false,
  });
  refresher.restart();
  await settle();
  refresher.request();
  assert.equal(reads.length, 2);
});

test("the event of a change of the page's own, arriving after the answer, adds at most one read", async () => {
  // While its read runs.
  {
    const { reads, refresher } = harness();
    refresher.restart();
    reads[0].finish();
    await settle();

    const release = refresher.hold();
    release({ read: true, resetIfInvalid: true });
    assert.equal(reads.length, 2);
    refresher.request();
    reads[1].finish();
    await settle();
    reads[2]?.finish();
    await settle();
    assert.equal(reads.length, 3, "one read for the change, one for its event");
  }
  // After its read ended.
  {
    const { reads, refresher } = harness();
    refresher.restart();
    reads[0].finish();
    await settle();

    const release = refresher.hold();
    release({ read: true, resetIfInvalid: true });
    reads[1].finish();
    await settle();
    refresher.request();
    reads[2]?.finish();
    await settle();
    assert.equal(reads.length, 3, "one read for the change, one for its event");
  }
});

test("once stopped, nothing is read: not a queued read, a release, a resume or a request", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  refresher.request();
  const release = refresher.hold();
  refresher.stop();

  reads[0].finish();
  await settle();
  release({ read: true });
  refresher.resume();
  refresher.request();
  await settle();
  assert.equal(reads.length, 1);
});

test("a screen mounted again after a stop reads again", async () => {
  const { reads, refresher } = harness();
  refresher.restart();
  refresher.stop();
  refresher.start();
  refresher.restart();
  assert.equal(reads.length, 2);
  reads[0].finish();
  await settle();
  assert.equal(reads.length, 2, "the read from before the stop starts nothing");
});

/** A probe the test answers by hand. */
function controlledProbe() {
  let answer: (found: CatalogProbeResult) => void = () => undefined;
  let calls = 0;
  const pending = new Promise<CatalogProbeResult>((resolve) => {
    answer = resolve;
  });
  return {
    probe: () => {
      calls += 1;
      return pending;
    },
    answer: (found: CatalogProbeResult) => answer(found),
    calls: () => calls,
  };
}

test("the degraded feed reads the history once per cycle, when the probe closes", async () => {
  const page = harness();
  const history = harness();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();
  const { probe, answer } = controlledProbe();

  const cycle = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: true,
  });
  // A live event asks for the history while the probe runs.
  history.refresher.request();
  assert.equal(
    history.reads.length,
    0,
    "nothing is read before the probe closes",
  );

  // The probe finds that the open source's sync ended.
  answer({ read: true, historyTouched: true });
  assert.equal(await cycle, true);
  await settle();
  history.reads[0]?.finish();
  page.reads[1]?.finish();
  await settle();
  assert.equal(history.reads.length, 1);
  assert.equal(page.reads.length, 2, "and the page once");
});

test("a tab shown again reads the history once, though the poll and the return share the probe", async () => {
  const page = harness();
  const history = harness({ hidden: true });
  page.refresher.restart();
  page.reads[0].finish();
  await settle();
  // Asked for while the tab was hidden.
  history.refresher.request();
  assert.equal(history.reads.length, 0);
  history.state.hidden = false;

  // The held poll and the return of the tab run with the same probe.
  const { probe, answer, calls } = controlledProbe();
  const poll = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: false,
  });
  const shown = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: true,
  });
  answer({ read: true, historyTouched: true });
  await Promise.all([poll, shown]);
  await settle();
  history.reads[0]?.finish();
  page.reads[1]?.finish();
  await settle();
  assert.equal(calls(), 2, "both cycles asked, the probe answered once");
  assert.equal(history.reads.length, 1);
  assert.equal(page.reads.length, 2);
});

test("a history read queued before the tab was hidden joins the read of its return", async () => {
  // The page and the history refresher that starts the history query, as the
  // screen wires them: a refresh cycle holds the history refresher itself.
  const page = harness();
  const history = harness();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();
  // A history read runs, and a live event queues one more behind it.
  history.refresher.restart();
  history.refresher.request();
  assert.equal(history.reads.length, 1);

  // The tab is hidden and shown again before the running read ends.
  page.state.hidden = true;
  history.state.hidden = true;
  page.state.hidden = false;
  history.state.hidden = false;
  const { probe, answer } = controlledProbe();
  const shown = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: true,
  });

  // The running read ends while the return still probes the syncs.
  history.reads[0].finish();
  await settle();
  assert.equal(
    history.reads.length,
    1,
    "the queued read waits for the probe instead of starting now",
  );

  answer({ read: false, historyTouched: false });
  await shown;
  await settle();
  assert.equal(history.reads.length, 2);
  history.reads[1].finish();
  page.reads[1]?.finish();
  await settle();
  assert.equal(
    history.reads.length,
    2,
    "one read covers the queued ask and the return",
  );
  assert.equal(page.reads.length, 2, "and the page reads once");
});

test("a sync answer that arrives after leaving the screen follows nothing and queries nothing", async () => {
  const page = harness();
  const history = harness();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();
  let probes = 0;
  const timers: Array<() => void> = [];
  const poller = createBackoffPoller({
    delaysMs: [5_000],
    isHidden: () => false,
    clock: {
      setTimeout: (callback) => {
        timers.push(callback);
        return timers.length;
      },
      clearTimeout: () => undefined,
    },
    poll: () =>
      runCatalogRefreshCycle({
        page: page.refresher,
        history: history.refresher,
        probe: async () => {
          probes += 1;
          return { read: true, historyTouched: true };
        },
        everything: false,
      }),
  });

  // A sync started before leaving is still being polled.
  poller.restart();
  // The screen goes away.
  page.refresher.stop();
  history.refresher.stop();

  // The mutation answers now.
  const answer = catalogSyncAnswered(
    page.refresher.isStopped(),
    EMPTY_CATALOG_SYNC_WATCH,
    { sourceId: "source-1", snapshotId: "snap-a", name: "Harbor" },
  );
  assert.equal(answer.kind, "ignored");

  // The poll that was due runs, and stops without asking anything.
  for (const timer of timers.splice(0)) timer();
  await settle();
  assert.equal(probes, 0);
  assert.equal(timers.length, 0, "no further poll is scheduled");
  assert.equal(page.reads.length, 1);
  assert.equal(history.reads.length, 0);
});

/** A clock whose timers the test fires by hand. */
function manualClock() {
  const timers = new Map<number, { callback: () => void; delayMs: number }>();
  let next = 0;
  return {
    clock: {
      setTimeout: (callback: () => void, delayMs: number) => {
        next += 1;
        timers.set(next, { callback, delayMs });
        return next;
      },
      clearTimeout: (handle: unknown) => {
        timers.delete(handle as number);
      },
    },
    pending: () => [...timers.values()],
    fireAll: () => {
      const due = [...timers.values()];
      timers.clear();
      for (const timer of due) timer.callback();
    },
  };
}

/** A probe run that never answers unless the test answers it. */
function stalledRun() {
  const runs: Array<{
    isCurrent: () => boolean;
    answer: (found: CatalogProbeResult) => void;
  }> = [];
  return {
    runs,
    run: (isCurrent: () => boolean) =>
      new Promise<CatalogProbeResult>((resolve) => {
        runs.push({ isCurrent, answer: resolve });
      }),
  };
}

test("a probe that never answers releases the reads it holds at its deadline", async () => {
  const page = harness();
  const history = harness();
  page.refresher.restart();
  page.reads[0].finish();
  history.refresher.restart();
  history.reads[0].finish();
  await settle();
  const { clock, pending, fireAll } = manualClock();
  const { runs, run } = stalledRun();
  const probe = createSharedCatalogProbe(run, { deadlineMs: 30_000, clock });

  const poll = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: false,
  });
  // Live events ask for both while the probe hangs.
  page.refresher.request();
  history.refresher.request();
  await settle();
  assert.equal(runs.length, 1);
  assert.deepEqual(
    pending().map((timer) => timer.delayMs),
    [30_000],
  );
  assert.equal(page.reads.length, 1, "held while the probe runs");
  assert.equal(history.reads.length, 1, "held while the probe runs");

  fireAll();
  assert.equal(await poll, true);
  await settle();
  assert.equal(page.reads.length, 2, "the held page ask is read");
  assert.equal(history.reads.length, 2, "the held history ask is read");
});

test("a tab shown again reads everything once when its probe never answers", async () => {
  const page = harness();
  const history = harness();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();
  const { clock, fireAll } = manualClock();
  const { run } = stalledRun();
  const probe = createSharedCatalogProbe(run, { clock });

  const shown = runCatalogRefreshCycle({
    page: page.refresher,
    history: history.refresher,
    probe,
    everything: true,
  });
  await settle();
  assert.equal(page.reads.length, 1);
  assert.equal(history.reads.length, 0);

  fireAll();
  await shown;
  await settle();
  assert.equal(page.reads.length, 2);
  assert.equal(history.reads.length, 1);
});

test("an answer after the deadline changes nothing and the next cycle probes again", async () => {
  const { clock, fireAll } = manualClock();
  const { runs, run } = stalledRun();
  const probe = createSharedCatalogProbe(run, { clock });

  const first = probe();
  assert.equal(probe(), first, "a second caller shares the probe under way");
  fireAll();
  assert.deepEqual(await first, { read: false, historyTouched: false });
  assert.equal(runs[0].isCurrent(), false, "the late run no longer counts");

  // The late answer of the first run reaches nobody.
  runs[0].answer({ read: true, historyTouched: true });
  await settle();

  const second = probe();
  assert.notEqual(second, first);
  assert.equal(runs.length, 2, "a new probe runs after the deadline");
  assert.equal(runs[1].isCurrent(), true);
  runs[1].answer({ read: true, historyTouched: false });
  assert.deepEqual(await second, { read: true, historyTouched: false });
});

test("a probe that answers in time clears its deadline and frees the next probe", async () => {
  const { clock, pending } = manualClock();
  const { runs, run } = stalledRun();
  const probe = createSharedCatalogProbe(run, { clock });

  const first = probe();
  runs[0].answer({ read: true, historyTouched: true });
  assert.deepEqual(await first, { read: true, historyTouched: true });
  assert.equal(pending().length, 0, "no deadline is left behind");

  void probe();
  assert.equal(runs.length, 2);
});
