import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, executeSync, parse, validate } from "graphql";
import { loadLocaleDictionary, t } from "../i18n/index.ts";
import en from "../i18n/locales/en.ts";
import * as operations from "../graphql/telegram.ts";
import {
  TELEGRAM_REFUSAL_KEYS,
  TELEGRAM_REASON_KEYS,
  identificationKeys,
  errorKey,
  historyState,
  focusTarget,
  restoreTelegramFocus,
  discoveryProgress,
  destinationChoices,
  clock,
  remaining,
  loginStep,
  qrPath,
  shouldPoll,
  selectedSuggestions,
  departuresEnded,
  leaveRequest,
  channelPage,
  type Channel,
  type Login,
  type ChannelRequest,
  type Filters,
} from "./telegram.ts";
import { resolveAppRoute } from "./routing.ts";
import { canAccessSettingsSection } from "./routes.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("file rows expose the identification source, including review cases", () => {
  for (const identificationSource of [
    "FILENAME",
    "CAPTION",
    "BOTH",
    "ALBUM",
    "POSTER",
    "CONFLICT",
  ]) {
    assert.ok(en[identificationKeys[identificationSource]]);
    const result = executeSync({
      schema,
      document: parse(operations.filesQuery),
      variableValues: { limit: 1, offset: 0 },
      rootValue: {
        telegramFiles: [
          {
            identificationSource,
            channelId: "1",
            channelName: "Bruma",
            messageId: 1,
            name: "E05.mp4",
            kind: "SERIES",
            totalSize: 12,
            parts: 1,
            situation: "AMBIGUOUS",
          },
        ],
      },
    });
    assert.equal(result.errors, undefined);
    assert.equal(
      (result.data?.telegramFiles as Record<string, unknown>[])[0]
        .identificationSource,
      identificationSource,
    );
  }
});

test("Telegram counts support the same kind and search as the inventory", () => {
  assert.deepEqual(
    validate(
      schema,
      parse(`query Counts($kind: String, $search: String) {
    telegramChannelCounts(kind: $kind, search: $search) { total suggested maybe none enabled absent archived }
  }`),
    ).map((e) => e.message),
    [],
  );
});

test("the settings page has a translated channels tab", () => {
  assert.ok(en["telegram.channels"]);
});

test("Telegram GraphQL documents validate and send secrets as variables", () => {
  assert.equal(Object.keys(operations).length, 21);
  for (const [name, source] of Object.entries(operations)) {
    const doc = parse(source);
    assert.deepEqual(
      validate(schema, doc).map((e) => e.message),
      [],
      name,
    );
    assert.doesNotMatch(source, /\b(?:apiId|apiHash|password|code|phone):\s*"/);
  }
});

test("catalog-only status never resolves login, credential or departure fields", () => {
  for (const canManageSystemSettings of [false, true]) {
    let logins = 0;
    let departures = 0;
    const result = executeSync({
      schema,
      document: parse(operations.statusQuery),
      variableValues: { canManageSystemSettings },
      rootValue: {
        telegramConnection: {
          connected: false,
          configured: true,
          revocationPending: true,
        },
        telegramDiscovery: { running: false, processed: 0 },
        telegramLogin() {
          logins++;
          return { phase: "IDLE" };
        },
        telegramDepartures() {
          departures++;
          return { running: false, channels: [] };
        },
      },
    });
    assert.equal(result.errors, undefined);
    assert.equal(logins, Number(canManageSystemSettings));
    assert.equal(departures, Number(canManageSystemSettings));
    const account = result.data?.telegramConnection as Record<string, unknown>;
    assert.equal(account.revocationPending, true);
    assert.equal("configured" in account, canManageSystemSettings);
    assert.equal("publicName" in account, canManageSystemSettings);
    assert.ok(result.data?.telegramDiscovery);
  }
});

test("logout retains the session for retry unless forget is explicit", () => {
  const calls: boolean[] = [];
  for (const variableValues of [{}, { forget: false }, { forget: true }]) {
    const result = executeSync({
      schema,
      document: parse(operations.logoutMutation),
      variableValues,
      rootValue: {
        logoutTelegram({ forget }: { forget: boolean }) {
          calls.push(forget);
          return true;
        },
      },
    });
    assert.equal(result.errors, undefined);
  }
  assert.deepEqual(calls, [false, false, true]);
});

for (const [file, keys] of [
  ["refusal", TELEGRAM_REFUSAL_KEYS],
  ["reason", TELEGRAM_REASON_KEYS],
] as const) {
  test("every Telegram " + file + " has a translation", () => {
    const rust = readFileSync(
      new URL(
        "../../../../crates/scryer-application/src/telegram/" + file + ".rs",
        import.meta.url,
      ),
      "utf8",
    );
    const codes = [
      ...rust.matchAll(/pub const \w+\s*:\s*&str\s*=\s*"([^"]+)"/g),
    ].map((m) => m[1]);
    assert.ok(codes.length > 0);
    assert.deepEqual(Object.keys(keys).sort(), codes.sort());
    for (const key of Object.values(keys)) assert.ok(en[key], key);
  });
}

test("only a coded error is translated, never a provider message", () => {
  const err = {
    graphQLErrors: [
      {
        message: "sensitive",
        extensions: {
          code: "VALIDATION_ERROR",
          reason: "TELEGRAM_INVALID_CODE",
        },
      },
    ],
  };
  assert.equal(errorKey(err), "telegram.refusal.invalidCode");
  assert.equal(
    errorKey(new Error("sensitive")),
    "telegram.refusal.unavailable",
  );
});

const qr: Login = {
  phase: "QR",
  qrUrl: "tg://login?token=example-_123",
  qrExpiresAt: "2026-01-01T00:00:05Z",
  expiresAt: "2026-01-01T00:10:00Z",
};
const now = Date.parse("2026-01-01T00:00:00Z");
test("login follows the server challenge and stops showing expired tokens", () => {
  for (const phase of ["QR", "CODE", "PASSWORD", "IDLE"] as const)
    assert.equal(loginStep({ ...qr, phase }, now), phase);
  assert.equal(loginStep(qr, now + 5000), "QR_EXPIRED");
  assert.equal(loginStep(qr, now + 600000), "EXPIRED");
  assert.equal(loginStep({ ...qr, phase: "PASSWORD" }, now + 5000), "PASSWORD");
});
test("deadlines round up, clamp at zero and ignore missing or invalid timestamps", () => {
  assert.equal(remaining(qr.qrExpiresAt, now + 4999), 1);
  assert.equal(remaining(qr.qrExpiresAt, now + 5001), 0);
  assert.equal(remaining(null, now), 0);
  assert.equal(remaining("bad", now), 0);
});
test("QR drawing contains only modules, has quiet margins and changes on renewal", () => {
  const first = qrPath(qr.qrUrl);
  assert.ok(first && first.size > 28);
  assert.match(first.path, /^M4 4h1v1h-1z/);
  assert.doesNotMatch(first.path, /token|example/);
  assert.notEqual(first.path, qrPath("tg://login?token=other")?.path);
  for (const invalid of [
    null,
    "https://example.invalid",
    "tg://login?token=a&x=1",
    "tg://login?token=" + "a".repeat(4000),
  ])
    assert.equal(qrPath(invalid), null);
});
test("poll only during a visible challenge or discovery", () => {
  for (const phase of ["QR", "CODE", "PASSWORD", "IDLE"] as const) {
    assert.equal(shouldPoll(phase, false, true), phase !== "IDLE");
    assert.equal(shouldPoll(phase, true, true), true);
    assert.equal(shouldPoll(phase, true, false), false);
  }
});
const row: Channel = {
  id: "-99999999999999999",
  name: "sample",
  username: null,
  kind: "CHANNEL",
  level: "SUGGESTED",
  enabled: false,
  present: true,
  archived: false,
  restricted: false,
  inexact: false,
  libraryId: null,
  reasons: [],
  missing: 0,
  history: {
    reading: false,
    filesRead: 0,
    exhausted: false,
    pendingHigh: 0,
    stopReason: null,
    lastReadAt: null,
  },
};

test("channel history distinguishes a gap, an active retry, and stopped monitoring", () => {
  assert.equal(historyState(row, true).key, "telegram.unread");
  const enabled = { ...row, enabled: true };
  const history = {
    ...row.history,
    lastReadAt: "2026-03-01T00:00:00Z",
    exhausted: true,
  };
  assert.equal(
    historyState({ ...enabled, history }, true).key,
    "telegram.current",
  );
  assert.equal(
    historyState({ ...enabled, history: { ...history, pendingHigh: 42 } }, true)
      .key,
    "telegram.partial",
  );
  assert.equal(
    historyState({ ...row, history }, true).reason,
    "telegram.refusal.channelDisabled",
  );
  const stopped = { ...history, stopReason: "TELEGRAM_FLOOD_WAIT" };
  assert.equal(
    historyState({ ...enabled, history: stopped }, true).reason,
    "telegram.refusal.floodWait",
  );
  // A dialog that never delivered a file explains itself instead of "unread".
  const withheld = historyState(
    {
      ...enabled,
      history: { ...row.history, stopReason: "TELEGRAM_HISTORY_WITHHELD" },
    },
    true,
  );
  assert.equal(withheld.key, "telegram.stopped");
  assert.equal(withheld.reason, "telegram.refusal.historyWithheld");
  assert.equal(
    historyState({ ...enabled, history: { ...stopped, reading: true } }, true)
      .key,
    "telegram.reading",
  );
  assert.equal(
    historyState({ ...enabled, history }, false).reason,
    "telegram.disconnected",
  );
});
test("batch activation is limited to checked, eligible suggestions on this page", () => {
  const rows = [
    row,
    { ...row, id: "2", enabled: true },
    { ...row, id: "3", present: false },
    { ...row, id: "4", level: "NONE" as const },
    { ...row, id: "5" },
  ];
  assert.deepEqual(selectedSuggestions(rows, new Set(["5", "previous"])), [
    row.id,
  ]);
});

test("leaving sends the names shown and adds sources only when included", () => {
  const rows = [
    { ...row, id: "1", name: "Alpha", enabled: false },
    { ...row, id: "2", name: "Beta", enabled: true },
  ];
  const alpha = { id: "1", name: "Alpha", sourceConfirmed: false };
  assert.deepEqual(leaveRequest(rows, false), [alpha]);
  assert.deepEqual(leaveRequest(rows, true), [
    alpha,
    { id: "2", name: "Beta", sourceConfirmed: true },
  ]);
  assert.deepEqual(leaveRequest([rows[1]], false), []);
});

test("the inventory refreshes once per batch, even if no read saw it running", () => {
  const batch = (running: boolean, startedAt: string | null) => ({
    running,
    startedAt,
    channels: [],
  });
  const none = batch(false, null);
  const first = batch(true, "2026-01-01T00:00:00Z");
  const ended = { ...first, running: false };
  assert.equal(departuresEnded(undefined, ended), false);
  assert.equal(departuresEnded(none, first), false);
  assert.equal(departuresEnded(first, first), false);
  assert.equal(departuresEnded(first, ended), true);
  assert.equal(departuresEnded(ended, ended), false);
  assert.equal(departuresEnded(none, ended), true);
  assert.equal(
    departuresEnded(ended, batch(false, "2026-01-01T00:05:00Z")),
    true,
  );
});

test("archive filters never offer an empty next page based on unfiltered totals", async () => {
  for (const archived of [true, false]) {
    const page = await channelPage(
      { archived },
      null,
      async (request) => {
        assert.equal(request.archived, archived);
        return Array.from({ length: Math.min(50, request.limit) }, (_, id) => ({
          ...row,
          id: String(id),
          archived,
        }));
      },
      {
        total: 100,
        suggested: 100,
        maybe: 0,
        none: 0,
        enabled: 0,
        absent: 0,
        archived: 50,
      },
    );
    assert.equal(page.rows.length, 50);
    assert.equal(page.next, null);
  }
});

test("filtered pages put suggestions first even across a level boundary", async () => {
  const filters: Filters = { kind: "GROUP", search: "series", enabled: false };
  const counts = {
    total: 110,
    suggested: 57,
    maybe: 4,
    none: 49,
    enabled: 10,
    archived: 0,
    absent: 0,
  };
  const calls: ChannelRequest[] = [];
  const read = async (request: ChannelRequest) => {
    calls.push(request);
    const n =
      request.level === "SUGGESTED" ? 53 : request.level === "MAYBE" ? 2 : 45;
    return Array.from({ length: n }, (_, i) => ({
      ...row,
      id: request.level + i,
      level: request.level,
    })).slice(request.offset, request.offset + request.limit);
  };
  const first = await channelPage(filters, null, read, counts);
  assert.equal(first.rows.length, 50);
  assert.ok(first.next);
  const second = await channelPage(filters, first.next, read, counts);
  assert.equal(second.rows.length, 50);
  assert.equal(second.rows[0].id, "SUGGESTED50");
  assert.equal(second.rows[3].id, "MAYBE0");
  assert.equal(second.rows[5].id, "NONE0");
  assert.equal(second.next, null);
  assert.equal(
    new Set([...first.rows, ...second.rows].map((r) => r.id)).size,
    100,
  );
  assert.ok(
    calls.every(
      (r) =>
        r.kind === "GROUP" &&
        r.search === "series" &&
        r.enabled === false &&
        r.limit <= 51,
    ),
  );
  const only = await channelPage(
    { ...filters, level: "MAYBE" },
    null,
    read,
    counts,
  );
  assert.equal(only.rows.length, 2);
  assert.equal(only.next, null);
});

test("Telegram settings require catalog management and have a direct route", () => {
  const result = resolveAppRoute("/settings/telegram");
  assert.equal(result.kind, "canonical");
  assert.equal(result.route.settingsSection, "telegram");
  assert.equal(
    canAccessSettingsSection("telegram", true, true, true, false),
    false,
  );
  assert.equal(
    canAccessSettingsSection("telegram", false, false, false, true),
    true,
  );
});
test("a full page ending exactly between levels points to the next nonempty level", async () => {
  const counts = {
    total: 51,
    suggested: 50,
    maybe: 0,
    none: 1,
    enabled: 0,
    archived: 0,
    absent: 0,
  };
  const page = await channelPage(
    {},
    null,
    async (req) => Array.from({ length: req.limit }, () => row),
    counts,
  );
  assert.deepEqual(page.next, { level: "NONE", offset: 0 });
});

test("library choices retain only the saved destination among hidden facets", () => {
  const libraries = [
    { id: "a", facet: "MOVIE", name: "A" },
    { id: "b", facet: "MOVIE", name: "B" },
    { id: "c", facet: "SERIES", name: "C" },
  ];
  const visible = (facet: string) => facet !== "MOVIE";
  assert.deepEqual(
    destinationChoices(libraries, "b", visible),
    libraries.slice(1),
  );
  assert.deepEqual(
    destinationChoices(libraries, null, visible),
    libraries.slice(2),
  );
});

test("timers remain readable across minute boundaries", () => {
  assert.deepEqual([0, 1, 59, 60, 601].map(clock), [
    "0:00",
    "0:01",
    "0:59",
    "1:00",
    "10:01",
  ]);
});

test("Telegram counts agree with the selected and processed amounts", async () => {
  await loadLocaleDictionary("pt_BR");
  const format = new Intl.NumberFormat("pt-BR").format;
  const progress = (count: number) =>
    t("telegram.progress", "pt_BR", discoveryProgress(count, format));
  assert.equal(
    t("telegram.activate", "pt_BR", { count: 1 }),
    "Ativar 1 sugerido",
  );
  assert.equal(
    t("telegram.activate", "pt_BR", { count: 2 }),
    "Ativar 2 sugeridos",
  );
  assert.match(progress(0), /0 processados$/);
  assert.match(progress(1), /1 processado$/);
  assert.match(progress(1200), /1\.200 processados$/);
  await loadLocaleDictionary("rus");
  for (const [count, noun] of [
    [1, "чат"],
    [2, "чата"],
    [11, "чатов"],
    [21, "чат"],
  ] as const) {
    assert.ok(t("telegram.activate", "rus", { count }).endsWith(" " + noun));
  }
});

test("focus follows the removed channel, falls back at the end, and respects focus elsewhere", () => {
  const list = "list";
  assert.equal(focusTarget(true, list, "next", "previous"), "next");
  assert.equal(focusTarget(true, list, null, "previous"), "previous");
  assert.equal(focusTarget(true, list, null, null), list);
  assert.equal(focusTarget(true, "section"), "section");
  assert.equal(focusTarget(false, list, "next", "previous"), null);
  assert.equal(focusTarget(false, "section"), null);
});

test("ref cleanup checks focus at removal, including disabled switches and a row's descendants", () => {
  const focused: string[] = [];
  const target = (id: string) => ({ focus: () => focused.push(id) });
  const button = {};
  const ownerDocument = { activeElement: button };
  const node = {
    ownerDocument,
    contains: (element: unknown) => element === button,
    tagName: "BUTTON",
    parentElement: { closest: () => target("row") },
    nextElementSibling: target("unrelated sibling"),
  };
  const detach = () => restoreTelegramFocus(node as unknown as HTMLElement)!;
  const disable = detach();
  disable();
  const afterTab = detach();
  ownerDocument.activeElement = {};
  afterTab();
  node.tagName = "LI";
  node.nextElementSibling = target("next row");
  const removeRow = detach();
  ownerDocument.activeElement = button;
  removeRow();
  assert.deepEqual(focused, ["row", "next row"]);
});
