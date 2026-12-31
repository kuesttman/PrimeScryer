import assert from "node:assert/strict";
import test from "node:test";
import { canAccessSettingsSection } from "./routes.ts";
import en from "../i18n/locales/en.ts";

test("only catalog managers can open download service reads", () => {
  assert.equal(
    canAccessSettingsSection("downloadService", false, false, true, false),
    false,
  );
  assert.equal(
    canAccessSettingsSection("downloadService", false, false, false, true),
    true,
  );
});

test("polls the visible area once on return and stops on disposal", async (t) => {
  const { watchArea, interval } = await import("./download-service.ts");
  t.mock.timers.enable({ apis: ["setInterval"] });
  const tab = Object.assign(new EventTarget(), { hidden: false });
  let calls = 0;
  const stop = watchArea(tab, "downloads", () => {
    calls++;
  });
  assert.equal(calls, 1);
  t.mock.timers.tick(4999);
  assert.equal(calls, 1);
  t.mock.timers.tick(1);
  assert.equal(calls, 2);
  tab.hidden = true;
  tab.dispatchEvent(new Event("visibilitychange"));
  t.mock.timers.tick(60000);
  assert.equal(calls, 2);
  tab.hidden = false;
  tab.dispatchEvent(new Event("visibilitychange"));
  assert.equal(calls, 3);
  stop();
  t.mock.timers.tick(60000);
  assert.equal(calls, 3);
  for (const area of ["health", "scans", "logs"] as const)
    assert.equal(interval(area), 60000);
});

test("empty pages advance the log cursor without losing the visible tail", async () => {
  const { appendLogs, progress, displayValue } =
    await import("./download-service.ts");
  const row = {
    at: "2026-01-01T00:00:00Z",
    level: "info",
    source: "batch",
    message: "fixture",
  };
  assert.deepEqual(
    appendLogs({ items: [row], next: "a" }, { items: [], next: "b" }),
    { items: [row], next: "b" },
  );
  assert.equal(
    appendLogs(null, { items: Array(600).fill(row), next: "c" }).items.length,
    500,
  );
  assert.equal(progress(12, null), null);
  assert.equal(progress(null, 50), null);
  assert.equal(progress(0, 50), 0);
  assert.equal(progress(51, 50), 100);
  assert.equal(displayValue(null, String, "?"), "?");
  assert.equal(displayValue(0, String, "?"), "0");
});

test("all service and local reasons have translations and unfamiliar codes stay visible", async () => {
  const { codeText, codeKeys } = await import("./download-service.ts");
  for (const code of [
    "SERVICE_OK",
    "SERVICE_PENDING",
    "SERVICE_RETRYING",
    "SERVICE_STALLED",
    "SERVICE_SILENT",
    "SERVICE_STOPPED",
    "SERVICE_UNKNOWN",
    "SESSION_OK",
    "SESSION_REFUSED",
    "DRIVE_OK",
    "DRIVE_FAILURES",
    "DISK_OK",
    "DISK_LOW",
    "INVENTORY_OK",
    "INVENTORY_MISSING",
    "INVENTORY_UNREADABLE",
    "INVENTORY_SHRUNK",
    "AUTH_REQUIRED",
    "PARAM_INVALID",
    "CURSOR_INVALID",
    "INTERNAL_ERROR",
    "STATE_UNAVAILABLE",
    "MFA_STEP_UP_REQUIRED",
    ...[
      "SETTINGS",
      "KEY",
      "VAULT",
      "DISABLED",
      "MISSING",
      "CONFLICT",
      "PARAMETERS",
      "TIMEOUT",
      "UNREACHABLE",
      "REDIRECT",
      "TOO_LARGE",
      "CONTRACT",
      "REMOTE",
      "BUSY",
    ].map((key) => "DOWNLOAD_SERVICE_" + key),
  ])
    assert.ok(en[codeKeys[code]], code);
  assert.match(
    codeText((k) => en[k], "FUTURE_CODE"),
    /FUTURE_CODE/,
  );
  assert.match(
    codeText((k) => en[k], "constructor"),
    /constructor/,
  );
});

const logRow = {
  at: "2026-01-01T00:00:00Z",
  level: "info",
  source: "batch",
  message: "fixture",
};

test("a rejected log cursor restarts once without mixing old entries", async () => {
  const { refreshLogs, mergeSnapshot } = await import("./download-service.ts");
  const cursors: (string | null)[] = [];
  const old = { items: [logRow], next: "expired" };
  const fresh = { items: [], next: "fresh" };
  const result = await refreshLogs(old, async (after) => {
    cursors.push(after);
    return after === "expired" ? "CURSOR_INVALID" : fresh;
  });
  assert.deepEqual(cursors, ["expired", null]);
  assert.deepEqual(result.logs, fresh);
  assert.equal(result.error, undefined);

  cursors.length = 0;
  const rejected = await refreshLogs(old, async (after) => {
    cursors.push(after);
    return "CURSOR_INVALID";
  });
  assert.deepEqual(cursors, ["expired", null]);
  assert.equal(rejected.logs, undefined);
  assert.equal(rejected.error, "CURSOR_INVALID");
  const snapshot = mergeSnapshot({ logs: old, moreLogs: true }, rejected);
  assert.equal(snapshot.logs, undefined);
  assert.ok(!snapshot.moreLogs);
});

test("log refresh stops after ten full pages and resumes at the saved cursor", async () => {
  const { refreshLogs } = await import("./download-service.ts");
  const cursors: (string | null)[] = [];
  const read = async (after: string | null) => {
    cursors.push(after);
    const next = String(cursors.length);
    return {
      items: Array(cursors.length < 12 ? 100 : 1).fill({
        ...logRow,
        message: next,
      }),
      next,
    };
  };
  const first = await refreshLogs(undefined, read);
  assert.deepEqual(cursors, [
    null,
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
  ]);
  assert.equal(first.moreLogs, true);
  assert.equal(first.logs?.items.length, 500);
  assert.equal(first.logs?.items[0].message, "6");
  const second = await refreshLogs(first.logs, read);
  assert.deepEqual(cursors.slice(10), ["10", "11"]);
  assert.equal(second.moreLogs, false);
  assert.equal(second.logs?.items.at(-1)?.message, "12");
});

test("a log refresh stops when hidden and keeps progress on a transient error", async () => {
  const { refreshLogs } = await import("./download-service.ts");
  const full = { items: Array(100).fill(logRow), next: "a" };
  let calls = 0;
  const stopped = await refreshLogs(
    undefined,
    async () => {
      calls++;
      return full;
    },
    () => calls === 0,
  );
  assert.equal(calls, 1);
  assert.deepEqual(stopped.logs, full);
  const failed = await refreshLogs(undefined, async (after) =>
    after === null ? full : "DOWNLOAD_SERVICE_TIMEOUT",
  );
  assert.deepEqual(failed.logs, full);
  assert.equal(failed.error, "DOWNLOAD_SERVICE_TIMEOUT");
});

test("a failed refresh preserves only the current area's last successful data", async () => {
  const { mergeSnapshot } = await import("./download-service.ts");
  const error = "DOWNLOAD_SERVICE_TIMEOUT";
  for (const key of ["health", "scans", "downloads"] as const) {
    const previous = { [key]: {} };
    assert.deepEqual(mergeSnapshot(previous, { error }), {
      ...previous,
      error,
    });
    assert.deepEqual(
      mergeSnapshot(previous, { error: "DOWNLOAD_SERVICE_MISSING" }),
      {
        error: "DOWNLOAD_SERVICE_MISSING",
      },
    );
    assert.deepEqual(mergeSnapshot({ ...previous, error }, previous), previous);
  }
});

test("missing connections and MFA use actionable messages", async () => {
  const { codeKeys } = await import("./download-service.ts");
  assert.equal(codeKeys.DOWNLOAD_SERVICE_MISSING, "downloadService.configure");
  assert.equal(codeKeys.MFA_STEP_UP_REQUIRED, "error.mfaStepUpRequired");
});

test("connection metadata alone does not finish loading enabled health", async () => {
  const { serviceLoading } = await import("./download-service.ts");
  const connection = {
    name: "fixture",
    baseUrl: "https://service.example",
    enabled: true,
    hasKey: true,
    checkedAt: null,
    resultCode: null,
  };
  assert.equal(serviceLoading({}), true);
  assert.equal(serviceLoading({ connection }), true);
  assert.equal(serviceLoading({ connection: null }), false);
  assert.equal(
    serviceLoading({ connection: { ...connection, enabled: false } }),
    false,
  );
  assert.equal(
    serviceLoading({ connection, error: "DOWNLOAD_SERVICE_TIMEOUT" }),
    false,
  );
});

test("detaching a focused action or disabling its fieldset preserves focus without scrolling", async () => {
  const { restoreServiceFocus } = await import("./download-service.ts");
  const field = {};
  const doc = { activeElement: field };
  const calls: FocusOptions[] = [];
  const node = {
    ownerDocument: doc,
    contains: (element: unknown) => element === field,
    closest: () => ({ focus: (options: FocusOptions) => calls.push(options) }),
  } as unknown as HTMLElement;
  const detach = () => restoreServiceFocus(node)!;
  detach()();
  const afterMoving = detach();
  doc.activeElement = {};
  afterMoving();
  assert.deepEqual(calls, [{ preventScroll: true }]);
});

test("confirming removal restores focus only when the dialog left it on the body", async () => {
  const { restoreRemovalFocus } = await import("./download-service.ts");
  const body = {};
  const doc = { activeElement: body, body };
  let calls = 0;
  const target = {
    ownerDocument: doc,
    focus: () => calls++,
  } as unknown as HTMLElement;
  const close = (node: HTMLElement | null) => {
    const event = new Event("close", { cancelable: true });
    restoreRemovalFocus(event, node);
    return event.defaultPrevented;
  };
  assert.equal(close(null), false);
  assert.equal(close(target), true);
  doc.activeElement = {};
  assert.equal(close(target), true);
  assert.equal(calls, 1);
});

test(
  "switching queue pages ignores a late poll for the previous cursor",
  { timeout: 10000 },
  async (t) => {
    const { watchSnapshots, mergeSnapshot } =
      await import("./download-service.ts");
    t.mock.timers.enable({ apis: ["setInterval"] });
    const tab = Object.assign(new EventTarget(), { hidden: false });
    const page = (source: string) => ({
      downloads: {
        inProgress: [],
        queue: {
          items: [{ source, status: "waiting", since: null }],
          total: 3,
          next: null,
        },
      },
    });
    let visible = page("first") as import("./download-service.ts").Snapshot;
    const publish = (next: typeof visible) => {
      visible = mergeSnapshot(visible, next);
    };
    const old = Promise.withResolvers<typeof visible>();
    const next = Promise.withResolvers<typeof visible>();
    const stop = watchSnapshots(tab, "downloads", () => old.promise, publish);
    stop();
    const cleanup = watchSnapshots(
      tab,
      "downloads",
      () => next.promise,
      publish,
    );
    t.after(cleanup);
    assert.deepEqual(visible, page("first"));
    next.resolve(page("next"));
    await next.promise;
    assert.deepEqual(visible, page("next"));
    old.resolve(page("late"));
    await old.promise;
    assert.deepEqual(visible, page("next"));
  },
);

test("retrying a failed page keeps the previous queue busy until the new response", async () => {
  const { mergeSnapshot, queuePage } = await import("./download-service.ts");
  const downloads = {
    inProgress: [],
    queue: { total: 1, items: [], next: "b" },
  };
  const first = { downloads, downloadCursor: null };
  const failed = mergeSnapshot(first, {
    error: "DOWNLOAD_SERVICE_TIMEOUT",
    failedPage: { cursor: "b", revision: 0 },
  });
  assert.equal(failed.downloads, downloads);
  assert.deepEqual(queuePage(failed, "b", 0), { paged: false, busy: false });
  assert.deepEqual(queuePage(failed, "b", 1), { paged: false, busy: true });
  const loaded = mergeSnapshot(failed, { downloads, downloadCursor: "b" });
  assert.deepEqual(queuePage(loaded, "b", 1), { paged: true, busy: false });
  assert.deepEqual(queuePage(loaded, null, 1), { paged: true, busy: true });
});
