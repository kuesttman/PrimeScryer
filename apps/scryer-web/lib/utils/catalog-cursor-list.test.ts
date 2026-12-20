import assert from "node:assert/strict";
import test from "node:test";

import {
  type CatalogCursorRead,
  createCatalogCursorList,
} from "./catalog-cursor-list.ts";
import type { CatalogProbeClock } from "./catalog-page-refresher.ts";
import {
  type CatalogTitleName,
  readCatalogPageWithNames,
} from "./catalog-comparison.ts";

type Page = {
  items: string[];
  nextCursor: string | null;
  status: "RUNNING" | "COMPLETE";
};

const settle = () => new Promise((resolve) => setImmediate(resolve));

/** Reads that answer when the test says so, with the cursor each asked for. */
function controlledReads() {
  const calls: Array<{
    cursor: string | null;
    answer: (read: CatalogCursorRead<Page>) => void;
  }> = [];
  return {
    calls,
    read: (cursor: string | null) =>
      new Promise<CatalogCursorRead<Page>>((resolve) => {
        calls.push({ cursor, answer: resolve });
      }),
    async answerLast(read: CatalogCursorRead<Page>) {
      calls[calls.length - 1].answer(read);
      await settle();
    },
  };
}

function manualClock() {
  const timers: Array<{
    callback: () => void;
    delayMs: number;
    live: boolean;
  }> = [];
  const clock: CatalogProbeClock = {
    setTimeout: (callback, delayMs) => {
      const timer = { callback, delayMs, live: true };
      timers.push(timer);
      return timer;
    },
    clearTimeout: (handle) => {
      if (handle) (handle as { live: boolean }).live = false;
    },
  };
  const live = () => timers.filter((timer) => timer.live);
  return {
    clock,
    live,
    async fire() {
      const [timer] = live();
      assert.ok(timer, "a timer is armed");
      timer.live = false;
      timer.callback();
      await settle();
    },
  };
}

const page = (
  items: string[],
  nextCursor: string | null = null,
  status: Page["status"] = "COMPLETE",
): CatalogCursorRead<Page> => ({
  page: { items, nextCursor, status },
  error: null,
});

const staleCursor = {
  graphQLErrors: [
    {
      message: "validation: cursor",
      extensions: {
        code: "VALIDATION_ERROR",
        reason: "CATALOG_COMPARISON_CURSOR_STALE",
      },
    },
  ],
};

function listWith(
  reads: ReturnType<typeof controlledReads>,
  options: {
    hidden?: { value: boolean };
    clock?: CatalogProbeClock;
    delaysMs?: number[];
  } = {},
) {
  const hidden = options.hidden ?? { value: false };
  return createCatalogCursorList<Page>({
    read: reads.read,
    describeError: () => "failed",
    isHidden: () => hidden.value,
    clock: options.clock,
    watch: options.delaysMs
      ? {
          active: (shown) => shown.status === "RUNNING",
          delaysMs: options.delaysMs,
        }
      : undefined,
  });
}

test("a cursor the server refuses reads the first page again, without a cursor", async () => {
  const reads = controlledReads();
  const list = listWith(reads);
  list.start();
  assert.deepEqual(
    reads.calls.map((call) => call.cursor),
    [null],
  );
  await reads.answerLast(page(["a"], "cursor-2"));

  list.goNext();
  assert.equal(list.getState().pageNumber, 2);
  assert.equal(reads.calls[1].cursor, "cursor-2");
  await reads.answerLast({ page: null, error: staleCursor });

  // The refusal is not shown: the list asks for its first page.
  assert.deepEqual(
    reads.calls.map((call) => call.cursor),
    [null, "cursor-2", null],
  );
  assert.equal(list.getState().pageNumber, 1);
  assert.equal(list.getState().error, null);
  await reads.answerLast(page(["b"]));
  assert.deepEqual(list.getState().page?.items, ["b"]);
});

test("a refused cursor on the first page is shown as the error it is", async () => {
  const reads = controlledReads();
  const list = listWith(reads);
  list.start();
  await reads.answerLast({ page: null, error: staleCursor });
  assert.equal(reads.calls.length, 1);
  assert.equal(list.getState().error, "failed");
});

test("a tab shown again reads once even when nothing was asked for", async () => {
  const reads = controlledReads();
  const hidden = { value: false };
  const list = listWith(reads, { hidden });
  list.start();
  await reads.answerLast(page(["a"]));

  hidden.value = true;
  hidden.value = false;
  list.shown();
  assert.equal(reads.calls.length, 2);
  await reads.answerLast(page(["a", "b"]));
  assert.deepEqual(list.getState().page?.items, ["a", "b"]);
});

test("asks made while the tab was hidden and its return make one read", async () => {
  const reads = controlledReads();
  const hidden = { value: false };
  const list = listWith(reads, { hidden });
  list.start();
  await reads.answerLast(page(["a"]));

  hidden.value = true;
  list.request();
  list.request();
  assert.equal(reads.calls.length, 1);
  hidden.value = false;
  list.shown();
  assert.equal(reads.calls.length, 2);
  await reads.answerLast(page(["a"]));
  assert.equal(reads.calls.length, 2);
});

test("a round under way is read again after each delay until it ends", async () => {
  const reads = controlledReads();
  const time = manualClock();
  const list = listWith(reads, {
    clock: time.clock,
    delaysMs: [5, 10, 20],
  });
  list.start();
  await reads.answerLast(page([], null, "RUNNING"));
  assert.deepEqual(
    time.live().map((timer) => timer.delayMs),
    [5],
  );

  await time.fire();
  assert.equal(reads.calls.length, 2);
  await reads.answerLast(page([], null, "RUNNING"));
  assert.deepEqual(
    time.live().map((timer) => timer.delayMs),
    [10],
  );

  await time.fire();
  // The round failed without an event: the read shows it, and the list
  // stops reading on its own.
  await reads.answerLast(page([], null, "COMPLETE"));
  assert.equal(reads.calls.length, 3);
  assert.deepEqual(time.live(), []);
});

test("the reads of a round under way stop once the delays run out", async () => {
  const reads = controlledReads();
  const time = manualClock();
  const list = listWith(reads, { clock: time.clock, delaysMs: [5, 10] });
  list.start();
  await reads.answerLast(page([], null, "RUNNING"));
  await time.fire();
  await reads.answerLast(page([], null, "RUNNING"));
  await time.fire();
  await reads.answerLast(page([], null, "RUNNING"));
  assert.equal(reads.calls.length, 3);
  assert.deepEqual(time.live(), []);

  // A live event still reads it.
  list.request();
  assert.equal(reads.calls.length, 4);
});

test("a hidden tab spends no read of a round under way until it is shown", async () => {
  const reads = controlledReads();
  const time = manualClock();
  const hidden = { value: false };
  const list = listWith(reads, {
    hidden,
    clock: time.clock,
    delaysMs: [5, 10],
  });
  list.start();
  await reads.answerLast(page([], null, "RUNNING"));

  hidden.value = true;
  await time.fire();
  assert.equal(reads.calls.length, 1);
  assert.deepEqual(time.live(), []);

  hidden.value = false;
  list.shown();
  assert.equal(reads.calls.length, 2);
  await reads.answerLast(page([], null, "RUNNING"));
  // The first delay was not spent while hidden.
  assert.deepEqual(
    time.live().map((timer) => timer.delayMs),
    [5],
  );
});

test("a stopped list reads nothing and drops what a read under way brings", async () => {
  const reads = controlledReads();
  const time = manualClock();
  const list = listWith(reads, { clock: time.clock, delaysMs: [5] });
  list.start();
  await reads.answerLast(page([], null, "RUNNING"));
  await time.fire();
  list.stop();
  await reads.answerLast(page(["late"], null, "RUNNING"));
  assert.deepEqual(list.getState().page?.items, []);
  assert.deepEqual(time.live(), []);
  list.request();
  assert.equal(reads.calls.length, 2);
});

/**
 * A list whose read is a page and then the names of its rows, as the
 * comparison screens read: both requests answer when the test says so.
 */
function twoPhaseList(hidden: { value: boolean }) {
  const pages: Array<(read: CatalogCursorRead<Page>) => void> = [];
  const names: Array<readonly string[]> = [];
  const list = createCatalogCursorList({
    read: (_cursor, isCurrent) =>
      readCatalogPageWithNames<string, Page>({
        readPage: () =>
          new Promise<CatalogCursorRead<Page>>((resolve) => {
            pages.push(resolve);
          }),
        readNames: async (ids) => {
          names.push(ids);
          return new Map(
            ids.map((id): [string, CatalogTitleName] => [
              id,
              { id, name: id, year: null, facet: "MOVIE" },
            ]),
          );
        },
        titleIds: (items) => items,
        isCurrent,
      }),
    describeError: () => "failed",
    isHidden: () => hidden.value,
  });
  return {
    list,
    names,
    async answerPage(read: CatalogCursorRead<Page>, index = pages.length - 1) {
      pages[index](read);
      await settle();
    },
    pageCount: () => pages.length,
  };
}

test("a tab hidden between the page and its names sends no names read; the return reads again", async () => {
  const hidden = { value: false };
  const { list, names, answerPage, pageCount } = twoPhaseList(hidden);
  list.start();
  assert.equal(pageCount(), 1);

  hidden.value = true;
  await answerPage(page(["title-a"], null, "RUNNING"));
  assert.deepEqual(names, [], "no names read starts while hidden");
  assert.equal(list.getState().page, null, "nothing of it is shown");
  assert.equal(list.getState().loading, false);
  assert.equal(pageCount(), 1, "and no page read either");

  hidden.value = false;
  list.shown();
  assert.equal(pageCount(), 2);
  await answerPage(page(["title-a"], null, "RUNNING"));
  assert.deepEqual(names, [["title-a"]]);
  assert.deepEqual(list.getState().page?.items, ["title-a"]);
});

test("a list stopped between the page and its names sends no names read", async () => {
  const hidden = { value: false };
  const { list, names, answerPage, pageCount } = twoPhaseList(hidden);
  list.start();
  list.stop();
  await answerPage(page(["title-a"]));
  assert.deepEqual(names, []);
  assert.equal(list.getState().page, null);
  list.request();
  assert.equal(pageCount(), 1, "a stopped list reads nothing more");
});

test("a read the list moved on from before its names sends no names read", async () => {
  const hidden = { value: false };
  const { list, names, answerPage, pageCount } = twoPhaseList(hidden);
  list.start();
  await answerPage(page(["title-a"], "cursor-2"));
  assert.deepEqual(names, [["title-a"]]);

  list.goNext();
  list.goPrevious();
  assert.equal(pageCount(), 3);
  // Page 2 answers after the list went back to page 1: no names for it.
  await answerPage(page(["title-b"]), 1);
  assert.deepEqual(names, [["title-a"]]);
  await answerPage(page(["title-c"]), 2);
  assert.deepEqual(names, [["title-a"], ["title-c"]]);
  assert.deepEqual(list.getState().page?.items, ["title-c"]);
});
