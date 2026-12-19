import assert from "node:assert/strict";
import test from "node:test";

import {
  type CatalogPageReadRequest,
  createCatalogPageRefresher,
} from "./catalog-page-refresher.ts";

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
