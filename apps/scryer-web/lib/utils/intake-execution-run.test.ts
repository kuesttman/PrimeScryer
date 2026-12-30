import assert from "node:assert/strict";
import test from "node:test";

import {
  createExecutionAttempts,
  executionControls,
  executionLocations,
  executionProgress,
  shouldPollRun,
  undoLocations,
  type ExecutionRun,
} from "./intake-execution-run.ts";

const original = { originalExecutionId: null, reason: null };

test("offers only controls valid for the execution state and direction", () => {
  const cases = {
    COPYING: [],
    APPROVED: ["start", "cancel"],
    QUEUED: ["pause", "cancel"],
    RUNNING: ["pause", "cancel"],
    PAUSED: ["resume", "cancel", "undo"],
    RECONCILING: ["pause", "cancel"],
    DONE: ["undo"],
    PARTIAL: ["undo"],
    CANCELLED: ["undo"],
    INTERRUPTED: [],
    FAILED: [],
  } satisfies Record<ExecutionRun["state"], string[]>;
  for (const [state, controls] of Object.entries(cases)) {
    assert.deepEqual(
      executionControls({ ...original, state: state as ExecutionRun["state"] }),
      controls,
      state,
    );
  }
  assert.deepEqual(
    executionControls({
      state: "COPYING",
      reason: null,
      originalExecutionId: "original",
    }),
    ["cancel"],
  );
  assert.deepEqual(
    executionControls({
      ...original,
      state: "PAUSED",
      reason: "INTAKE_EXEC_EFFECT_DIVERGED",
    }),
    ["close", "undo"],
  );
  assert.deepEqual(
    executionControls({
      ...original,
      state: "PAUSED",
      reason: "INTAKE_EXEC_RESTORED",
    }),
    ["cancel"],
  );
  assert.deepEqual(
    executionControls({
      ...original,
      state: "RECONCILING",
      reason: "INTAKE_EXEC_CANCEL_REQUESTED",
    }),
    [],
  );
});

test("only active execution states schedule a refresh", () => {
  for (const active of [
    "COPYING",
    "QUEUED",
    "RUNNING",
    "RECONCILING",
  ] as const) {
    assert.ok(shouldPollRun(active, true), active);
    assert.ok(!shouldPollRun(active, false), active);
  }
  for (const idle of [
    "APPROVED",
    "PAUSED",
    "DONE",
    "PARTIAL",
    "CANCELLED",
    "FAILED",
    "INTERRUPTED",
    undefined,
  ] as const) {
    assert.ok(!shouldPollRun(idle), idle);
  }
});

test("progress uses every reported state and only credits confirmed actions", () => {
  assert.deepEqual(
    executionProgress([
      { state: "DRIVE_CONFIRMED", count: 150 },
      { state: "DIVERGED", count: 1 },
      { state: "SKIPPED", count: 19 },
      { state: "PENDING", count: 30 },
    ]),
    { confirmed: 150, total: 200, percent: 75 },
  );
  assert.deepEqual(executionProgress([]), {
    confirmed: 0,
    total: 0,
    percent: 0,
  });
});

test("distinguishes the proposed destination from observed proof", () => {
  const effect = {
    before: { path: "Entrada/A" },
    destinationPath: "Descartados/A",
    createsFolder: false,
    after: null,
  };
  assert.deepEqual(executionLocations(effect), {
    before: "Entrada/A",
    after: "Descartados/A",
    proven: false,
  });
  assert.deepEqual(
    executionLocations({ ...effect, after: { path: "Drive/Descartados/A" } }),
    {
      before: "Entrada/A",
      after: "Drive/Descartados/A",
      proven: true,
    },
  );
  assert.deepEqual(undoLocations({ origin: effect.before, archived: null }), {
    before: null,
    after: "Entrada/A",
    proven: false,
  });
  assert.deepEqual(
    undoLocations({
      origin: effect.before,
      archived: { path: "Descartados/A" },
    }),
    {
      before: "Descartados/A",
      after: "Entrada/A",
      proven: false,
    },
  );
});

test("shows a new folder as a destination with no previous location", () => {
  assert.deepEqual(
    executionLocations({
      createsFolder: true,
      before: { path: "Descartados/Nova" },
      after: null,
      destinationPath: null,
    }),
    {
      before: null,
      beforeMissing: true,
      after: "Descartados/Nova",
      proven: false,
    },
  );
});

test("reuses a request ID only for the same retry payload", () => {
  let next = 0;
  const attempts = createExecutionAttempts(() => String(++next));
  const first = attempts.idFor(["start", "42", 3]);
  assert.equal(attempts.idFor(["start", "42", 3]), first);
  assert.notEqual(attempts.idFor(["start", "42", 4]), first);
  assert.equal(attempts.idFor(["start", "42", 3]), first);
  attempts.clear(["start", "42", 3]);
  assert.notEqual(attempts.idFor(["start", "42", 3]), first);
});
