import assert from "node:assert/strict";
import test from "node:test";

import { createCatalogDecisionLock } from "./catalog-decision-lock.ts";

/** A task that ends when the test says so. */
function controlledTask() {
  let finish: () => void = () => undefined;
  let fail: (error: Error) => void = () => undefined;
  let started = 0;
  const task = () => {
    started += 1;
    return new Promise<void>((resolve, reject) => {
      finish = resolve;
      fail = reject;
    });
  };
  return {
    task,
    started: () => started,
    finish: () => finish(),
    fail: (error: Error) => fail(error),
  };
}

const settle = () => new Promise((resolve) => setImmediate(resolve));

test("a key stays locked until its own decision answers, whatever answers first", async () => {
  const lock = createCatalogDecisionLock();
  const a = controlledTask();
  const b = controlledTask();

  const ranA = lock.run("key-a", a.task);
  const ranB = lock.run("key-b", b.task);
  assert.deepEqual([...lock.pending()].sort(), ["key-a", "key-b"]);

  // B answers first: only B is freed.
  b.finish();
  assert.equal(await ranB, true);
  assert.deepEqual([...lock.pending()], ["key-a"]);

  // A second decision on A while the first is in flight is not sent.
  const again = controlledTask();
  assert.equal(await lock.run("key-a", again.task), false);
  assert.equal(again.started(), 0);
  assert.deepEqual([...lock.pending()], ["key-a"]);

  // A's own answer frees A.
  a.finish();
  assert.equal(await ranA, true);
  assert.deepEqual([...lock.pending()], []);

  const after = controlledTask();
  const ranAfter = lock.run("key-a", after.task);
  assert.equal(after.started(), 1);
  after.finish();
  assert.equal(await ranAfter, true);
});

test("a failed decision frees its key", async () => {
  const lock = createCatalogDecisionLock();
  const a = controlledTask();
  const ran = lock.run("key-a", a.task);
  a.fail(new Error("network"));
  await assert.rejects(ran);
  await settle();
  assert.deepEqual([...lock.pending()], []);
});

test("the pending set is the same object until it changes, and listeners hear each change", async () => {
  const lock = createCatalogDecisionLock();
  let heard = 0;
  const unsubscribe = lock.subscribe(() => {
    heard += 1;
  });
  const before = lock.pending();
  assert.equal(lock.pending(), before);

  const a = controlledTask();
  const ran = lock.run("key-a", a.task);
  const during = lock.pending();
  assert.notEqual(during, before);
  assert.equal(lock.pending(), during);
  assert.equal(heard, 1);

  a.finish();
  await ran;
  assert.equal(heard, 2);

  unsubscribe();
  const b = controlledTask();
  const ranB = lock.run("key-b", b.task);
  b.finish();
  await ranB;
  assert.equal(heard, 2);
});
