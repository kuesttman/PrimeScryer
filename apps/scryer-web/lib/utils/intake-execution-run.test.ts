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
    executionProgress({
      counts: [
        { state: "DRIVE_CONFIRMED", count: 150 },
        { state: "DIVERGED", count: 1 },
        { state: "SKIPPED", count: 19 },
        { state: "PENDING", count: 30 },
      ],
      totalFileCount: 190,
      confirmedFileCount: 145,
    }),
    {
      files: { confirmed: 145, total: 190 },
      folders: { confirmed: 5, total: 10 },
      percent: 75,
    },
  );
  assert.deepEqual(
    executionProgress({ counts: [], totalFileCount: 0, confirmedFileCount: 0 }),
    {
      files: { confirmed: 0, total: 0 },
      folders: { confirmed: 0, total: 0 },
      percent: 0,
    },
  );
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

test("anchors only intake-relative paths to the full origin", () => {
  const source = {
    sourceDriveName: "Shared",
    sourceFolderName: "Inbox",
    sourceFolderPath: "Downloads/Inbox",
  };
  const effect = {
    before: { path: "Show/A.mkv" },
    after: null,
    destinationPath: "Downloads/Discard/Show/A.mkv",
    createsFolder: false,
  };
  assert.deepEqual(executionLocations(effect, source), {
    before: "Shared/Downloads/Inbox/Show/A.mkv",
    after: "Shared/Downloads/Discard/Show/A.mkv",
    proven: false,
  });
  assert.deepEqual(
    undoLocations(
      {
        origin: effect.before,
        archived: { path: effect.destinationPath },
      },
      source,
    ),
    {
      before: "Shared/Downloads/Discard/Show/A.mkv",
      after: "Shared/Downloads/Inbox/Show/A.mkv",
      proven: false,
    },
  );
  assert.deepEqual(
    executionLocations(
      {
        ...effect,
        before: { path: effect.destinationPath },
        after: { path: effect.before.path },
      },
      source,
      true,
    ),
    {
      before: "Shared/Downloads/Discard/Show/A.mkv",
      after: "Shared/Downloads/Inbox/Show/A.mkv",
      proven: true,
    },
  );
});

test("uses the drive once for root intake and marks the unknown prefix for old batches", () => {
  const effect = {
    before: { path: "Show/A.mkv" },
    after: null,
    destinationPath: "Discard/A.mkv",
    createsFolder: false,
  };
  for (const [sourceFolderName, sourceFolderPath, expected] of [
    ["Shared", "", "Shared/Show/A.mkv"],
    ["Outros", null, "Shared/…/Outros/Show/A.mkv"],
  ] as const) {
    const source = {
      sourceDriveName: "Shared",
      sourceFolderName,
      sourceFolderPath,
    };
    assert.equal(executionLocations(effect, source).before, expected);
    assert.equal(
      undoLocations({ origin: effect.before, archived: null }, source).after,
      expected,
    );
  }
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
