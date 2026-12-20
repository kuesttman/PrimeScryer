import assert from "node:assert/strict";
import test from "node:test";

import {
  type CatalogProbeResult,
  createCatalogPageRefresher,
} from "./catalog-page-refresher.ts";
import { createCatalogSourcesRefresh } from "./catalog-sources-refresh.ts";

const settle = () => new Promise((resolve) => setImmediate(resolve));

/** A refresher whose reads, like the screen's queries, end when told to. */
function query(screen: { hidden: boolean }) {
  const reads: Array<{ finish: () => void }> = [];
  const refresher = createCatalogPageRefresher({
    read: () =>
      new Promise<void>((resolve) => {
        reads.push({ finish: () => resolve() });
      }),
    isHidden: () => screen.hidden,
  });
  return { reads, refresher };
}

/** A probe of the syncs that answers when told to. */
function controlledProbe() {
  let answer: (found: CatalogProbeResult) => void = () => undefined;
  let calls = 0;
  return {
    probe: () => {
      calls += 1;
      return new Promise<CatalogProbeResult>((resolve) => {
        answer = resolve;
      });
    },
    answer: (found: CatalogProbeResult) => answer(found),
    calls: () => calls,
  };
}

/** The screen's wiring over a page query and a history query. */
function screenWiring() {
  const screen = { hidden: false };
  const page = query(screen);
  const history = query(screen);
  const probe = controlledProbe();
  const wiring = createCatalogSourcesRefresh({
    page: page.refresher,
    history: history.refresher,
    probe: probe.probe,
    isHidden: () => screen.hidden,
  });
  return { screen, page, history, probe, wiring };
}

test("a history ask queued before the tab was hidden joins the one read of its return (PSC-62)", async () => {
  const { screen, page, history, probe, wiring } = screenWiring();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();

  // The history opens and its read runs; a live event asks for one more.
  history.refresher.restart();
  wiring.refreshHistory();
  assert.equal(history.reads.length, 1);

  // The tab is hidden, and another event asks for the history meanwhile.
  screen.hidden = true;
  wiring.refreshHistory();
  assert.equal(history.reads.length, 1, "nothing is read while hidden");

  // The tab is shown again: the return probes the syncs.
  screen.hidden = false;
  const shown = wiring.refreshAll();
  assert.equal(probe.calls(), 1);

  // The read that was running ends while the return still probes. The asks
  // queued behind it wait for the probe instead of reading now.
  history.reads[0].finish();
  await settle();
  assert.equal(
    history.reads.length,
    1,
    "the queued asks wait for the probe that holds the history query",
  );
  assert.equal(page.reads.length, 1);

  probe.answer({ read: false, historyTouched: false });
  await shown;
  await settle();
  assert.equal(history.reads.length, 2, "one read covers every ask");
  assert.equal(page.reads.length, 2, "and the page reads once");

  history.reads[1].finish();
  page.reads[1].finish();
  await settle();
  assert.equal(history.reads.length, 2);
  assert.equal(page.reads.length, 2);
});

test("the backstop poll reads only what the probe found ended", async () => {
  const { page, history, probe, wiring } = screenWiring();
  page.refresher.restart();
  page.reads[0].finish();
  history.refresher.restart();
  history.reads[0].finish();
  await settle();

  // An ask from the feed arrives while the poll probes: it waits for it.
  const polled = wiring.poll();
  wiring.refreshHistory();
  await settle();
  assert.equal(history.reads.length, 1);

  probe.answer({ read: true, historyTouched: false });
  assert.equal(await polled, true);
  await settle();
  assert.equal(page.reads.length, 2, "the sync that ended reads the page");
  assert.equal(history.reads.length, 2, "the feed's ask still reads once");
});

test("a hidden tab reads nothing on a refresh; its return reads the page once", async () => {
  const { screen, page, probe, wiring } = screenWiring();
  page.refresher.restart();
  page.reads[0].finish();
  await settle();

  screen.hidden = true;
  await wiring.refreshAll();
  assert.equal(probe.calls(), 0);
  assert.equal(page.reads.length, 1);

  screen.hidden = false;
  page.refresher.resume();
  assert.equal(page.reads.length, 2);
});
