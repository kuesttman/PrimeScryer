import assert from "node:assert/strict";
import test from "node:test";
import { jobRunRefusalKey } from "./activity-jobs.ts";
import {
  bandwidthServers,
  decimalSize,
  diskUsage,
  latestGood,
  pollServers,
  limitsDraft,
  limitsInput,
  operationSummary,
  pauseErrors,
  pauseSegments,
  validCap,
  type Limits,
  type PauseWindow,
  type Summary,
} from "./operation-servers.ts";

const pause: PauseWindow = {
  enabled: true,
  name: "A",
  kind: "TASK_1",
  days: ["SUNDAY"],
  from: "23:00",
  until: "01:30",
};
const limits: Limits = {
  bandwidth: [{ serverId: "s1", mbps: 1 }],
  driveQuotaGb: 123,
  quotaAction: "PAUSE",
  pauses: [pause],
};

test("Drive uses decimal GB even for string Longs and small transfers", () => {
  assert.equal(decimalSize("1250000000", "pt-BR"), "1,25 GB");
  assert.equal(decimalSize(0, "en"), "0 B");
  assert.equal(decimalSize(999, "en"), "999 B");
  assert.equal(decimalSize("1000000000000", "en"), "1 TB");
});

test("disk warning starts at exactly 90% before rounding", () => {
  const disk = (free: number) =>
    diskUsage({ diskFreeBytes: String(free), diskTotalBytes: 10000 });
  assert.equal(disk(1001).warning, false);
  assert.deepEqual(disk(1000), { warning: true, percent: 90 });
  assert.deepEqual(disk(0), { warning: true, percent: 100 });
});

test("group only live traffic and hide summary when there are no servers or applicable limits", () => {
  const data: Summary = {
    externalServers: [],
    externalDriveUsage: { totalBytes: "42" },
    operationsLimits: {
      bandwidth: [],
      driveQuotaGb: null,
      pauses: [{ enabled: false }],
    },
  };
  assert.equal(operationSummary(data), null);
  data.operationsLimits.pauses[0].enabled = true;
  assert.equal(operationSummary(data)?.mbps, null);
  data.operationsLimits.pauses = [];
  data.externalServers.push({ bandwidthMbps: 99, noSignal: true });
  assert.equal(operationSummary(data)?.mbps, null);
  data.externalServers.push({ bandwidthMbps: 0, noSignal: false });
  assert.equal(operationSummary(data)?.mbps, 0);
  data.externalServers.push(
    { bandwidthMbps: 2.5, noSignal: false },
    { bandwidthMbps: 3, noSignal: false },
  );
  assert.deepEqual(operationSummary(data), {
    mbps: 5.5,
    used: "42",
    quota: null,
  });
  data.externalServers = [];
  data.operationsLimits.bandwidth = [{ mbps: 200 }];
  assert.ok(operationSummary(data));
  data.operationsLimits = limits;
  assert.equal(operationSummary(data)?.quota, 123);
});

test("saving preserves unreported servers, omits cleared caps and never sends GraphQL metadata", () => {
  const returned = {
    ...limits,
    pauses: [{ ...pause, __typename: "OperationsPause" }],
  };
  const draft = limitsDraft(returned);
  assert.deepEqual(bandwidthServers([], returned.bandwidth), [["s1", "s1"]]);
  assert.deepEqual(limitsInput(draft), limits);
  draft.caps.set("s1", "");
  draft.caps.set("s2", "125");
  draft.quota = "";
  assert.deepEqual(limitsInput(draft), {
    ...limits,
    driveQuotaGb: null,
    bandwidth: [{ serverId: "s2", mbps: 125 }],
  });
});

test("only blank or positive GraphQL Int caps are valid", () => {
  for (const value of ["-1", "0", "1.5", "1e3", " ", "2147483648"])
    assert.equal(validCap(value), false);
  for (const value of ["", "1", "2147483647"]) assert.ok(validCap(value));
  const draft = limitsDraft(limits);
  for (let i = 2; i <= 64; i++) draft.caps.set("s" + i, "1");
  assert.ok(limitsInput(draft));
  draft.caps.set("s65", "1");
  assert.equal(limitsInput(draft), null);
});

test("overnight pauses split at midnight and equal times, bad kinds and missing weekdays are rejected", () => {
  assert.deepEqual(pauseSegments(pause), [
    [1380, 1440],
    [0, 90],
  ]);
  assert.deepEqual(pauseSegments({ ...pause, from: "00:00" }), [[0, 90]]);
  assert.ok(pauseErrors({ ...pause, days: [] }).days);
  assert.ok(pauseErrors({ ...pause, until: "23:00" }).until);
  assert.ok(pauseErrors({ ...pause, from: "24:00" }).from);
  assert.ok(pauseErrors({ ...pause, kind: "A__B" }).kind);
  assert.ok(pauseErrors({ ...pause, name: " " }).name);
  assert.equal(
    limitsInput({
      ...limitsDraft(limits),
      pauses: [{ ...pause, kind: "bad" }],
    }),
    null,
  );
});

test("limit refusals use typed reasons regardless of wording", () => {
  for (const [suffix, key] of [
    ["QUOTA", "invalidQuota"],
    ["BANDWIDTH", "invalidBandwidth"],
    ["WINDOW", "invalidWindow"],
  ]) {
    const reason = "OPERATIONS_LIMITS_INVALID_" + suffix;
    assert.equal(
      jobRunRefusalKey({
        graphQLErrors: [
          { message: "?", extensions: { code: "VALIDATION_ERROR", reason } },
        ],
      }),
      "operations." + key,
    );
    assert.equal(
      jobRunRefusalKey({ graphQLErrors: [{ message: reason }] }),
      null,
    );
  }
});

test("a failed refresh keeps the last good answer and polling goes on", () => {
  const first = { load: 1 };
  const second = { load: 2 };
  assert.equal(latestGood(undefined, {}), undefined);
  assert.equal(latestGood(undefined, { data: first }), first);
  // urql drops data on a failed request; partial data is not a good answer.
  assert.equal(latestGood(first, { error: new Error("x") }), first);
  assert.equal(
    latestGood(first, { data: second, error: new Error("x") }),
    first,
  );
  assert.equal(latestGood(first, { data: second }), second);
  const idle = { visible: true, fetching: false, denied: false };
  assert.ok(pollServers(idle));
  assert.equal(pollServers({ ...idle, visible: false }), false);
  assert.equal(pollServers({ ...idle, fetching: true }), false);
  assert.equal(pollServers({ ...idle, denied: true }), false);
});
