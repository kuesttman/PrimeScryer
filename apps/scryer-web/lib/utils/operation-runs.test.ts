import assert from "node:assert/strict";
import test from "node:test";
import { progressPercent, progressText } from "./job-progress.ts";
import {
  normalizeActivityJobRun,
  jobRunCancelOffered,
  jobRunControls,
  jobRunRefusalKey,
  type ActivityJobRun,
} from "./activity-jobs.ts";
import {
  applyOperationEvent,
  groupOperations,
  externalCommands,
  operationStatusKey,
  nextSignalCheck,
  operationRate,
  operationRun,
  type OperationPayload,
} from "./operation-runs.ts";

const raw = {
  id: "a",
  jobKey: "EXTERNAL_WORK",
  status: "RUNNING",
  controls: { pausable: true, cancellable: true },
  progress: { done: "1024", total: 2048, unit: "BYTES", rate: 1024 },
  externalWork: { noSignal: false, failed: "2", items: [] },
};
const run = normalizeActivityJobRun(raw)!;

test("byte progress uses binary units, including without a total", () => {
  const format = (_key: string, values?: Record<string, unknown>) =>
    [values?.done, values?.total].filter(Boolean).join("/");
  assert.equal(progressText(run, format), "1.0 KiB/2.0 KiB");
  assert.equal(progressPercent(run), 50);
  for (const total of [null, 0, NaN]) {
    const partial = { ...run, progress: { ...run.progress, total } };
    assert.equal(progressPercent(partial), null);
    if (total === null) assert.equal(progressText(partial, format), "1.0 KiB");
  }
  assert.equal(
    progressPercent({ ...run, progress: { ...run.progress, done: -1 } }),
    0,
  );
  assert.equal(
    progressPercent({ ...run, progress: { ...run.progress, done: 3000 } }),
    100,
  );
});

test("external runs never offer controls to a non-manager", () => {
  assert.equal(jobRunCancelOffered(run, false), false);
});

test("a known external failure has a translation even if its sentence changes", () => {
  assert.equal(
    jobRunRefusalKey({
      graphQLErrors: [
        {
          message: "fixture",
          extensions: {
            code: "VALIDATION_ERROR",
            reason: "EXTERNAL_WORK_CAPACITY",
          },
        },
      ],
    }),
    "operations.refusal.capacity",
  );
});

const fixture = (patch: Partial<OperationPayload> = {}) =>
  operationRun({
    ...raw,
    status: "RUNNING",
    externalWork: {
      ...raw.externalWork,
      message: null,
      lastReportAt: "2026-12-30T12:00:00Z",
      timeoutMinutes: 5,
    },
    ...patch,
  })!;

test("signal loss takes precedence, item errors do not stop an active job", () => {
  const active = fixture(),
    paused = fixture({ id: "p", status: "PAUSED" });
  const lost = fixture({
    id: "s",
    externalWork: { ...active.externalWork!, noSignal: true },
  });
  assert.deepEqual(
    groupOperations([
      active,
      paused,
      lost,
      fixture({ status: "CANCELLING" }),
      fixture({ status: "QUEUED" }),
    ]),
    { running: [active], paused: [paused], problem: [lost] },
  );
  assert.equal(
    nextSignalCheck([active, lost]),
    Date.parse("2026-12-30T12:05:00Z"),
  );
  assert.equal(nextSignalCheck([lost]), null);
  const rate = (unit: ActivityJobRun["progress"]["unit"]) =>
    operationRate(
      { ...active, rate: 1024, progress: { ...active.progress, unit } },
      (key, v) => `${key.split(".").pop()}(${v?.done ?? v?.value})`,
    );
  assert.equal(rate("BYTES"), "perSecond(bytes(1.0 KiB))");
  assert.equal(rate("ITEMS"), `perSecond(items(${(1024).toLocaleString()}))`);
  assert.equal(rate("SECONDS"), `${(1024).toLocaleString()}×`);
  assert.equal(rate(null), `perSecond(${(1024).toLocaleString()})`);
  assert.equal(
    operationRate(lost, () => ""),
    null,
  );
  for (const status of ["QUEUED", "PAUSED", "CANCELLING"] as const)
    assert.equal(
      operationRate({ ...active, rate: 1, status }, () => "text"),
      null,
    );
});

test("control choices follow state, ownership, capabilities and transcode availability", () => {
  const active = fixture();
  assert.deepEqual(jobRunControls(active, false, true), []);
  assert.deepEqual(jobRunControls(active, true, true), ["pause", "cancel"]);
  assert.deepEqual(
    jobRunControls(
      { ...active, controls: { cancellable: false, pausable: false } },
      true,
      true,
    ),
    [],
  );
  for (const status of ["CANCELLING", "FAILED", "COMPLETED"] as const)
    assert.deepEqual(jobRunControls(fixture({ status }), true, true), []);
  const paused = fixture({ status: "PAUSED" });
  assert.deepEqual(jobRunControls(paused, true, true), ["resume", "cancel"]);
  assert.deepEqual(
    jobRunControls({ ...paused, jobKey: "TRANSCODE" }, false, false),
    [],
  );
  assert.deepEqual(
    jobRunControls({ ...active, jobKey: "TITLE_RENAME" }, false, true),
    ["pause", "cancel"],
  );
});

test("replaying updates over a snapshot replaces a run and drops it when it ends", () => {
  const runs = new Map([["a", fixture()]]);
  applyOperationEvent(runs, fixture({ status: "PAUSED" }));
  assert.equal(runs.get("a")?.status, "PAUSED");
  applyOperationEvent(runs, fixture({ status: "WARNING" }));
  assert.equal(runs.size, 0);
});

test("external commands and stopping status follow the wire contract", () => {
  assert.deepEqual(externalCommands, {
    pause: "PAUSE",
    resume: "RESUME",
    cancel: "STOP",
  });
  assert.equal(operationStatusKey("CANCELLING"), "operations.stopping");
  assert.equal(operationStatusKey("PAUSED"), "jobs.status.paused");
});

test("unknown units still show the amount and never invent a total", () => {
  const unknown = {
    ...run,
    progress: { ...run.progress, unit: null, total: null },
  };
  const single = {
    ...run,
    progress: { ...run.progress, done: 1, unit: "ITEMS" as const, total: null },
  };
  assert.equal(
    progressText(unknown, () => ""),
    (1024).toLocaleString(),
  );
  assert.equal(
    progressText(single, (_, values) => String(values?.count)),
    "1",
  );
  assert.equal(
    operationRate({ ...fixture(), rate: null }, () => ""),
    null,
  );
});
