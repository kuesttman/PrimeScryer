import assert from "node:assert/strict";
import test from "node:test";

import {
  accountChange,
  accountFilePending,
  accountKindPatch,
  accountDraftBlank,
  accountStatus,
  accountSummary,
  addAccountDraft,
  draftFromAccount,
  expirationWithDate,
  expirationWithTime,
  localExpirationToUtc,
  newAccountDraft,
  saveAccountChanges,
  utcToLocalExpiration,
  type CatalogAccount,
} from "./catalog-source-accounts.ts";

const saved: CatalogAccount = {
  id: "account-0",
  label: "Demo",
  kind: "XTREAM",
  hasUrl: true,
  expiresAt: "2030-01-04T12:00:00Z",
  enabled: true,
  connections: 2,
};

const now = Date.parse("2030-01-02T12:00:00Z");
const draft = (key: string) => ({
  ...newAccountDraft(key, `Demo ${key}`),
  url: "https://playlist.example.invalid/file.m3u",
});

test("a new Xtream account copies the server entered in this session and starts with empty credentials", () => {
  const previous = {
    ...draftFromAccount(saved),
    server: "https://xtream.example.invalid",
    username: "demo-user",
    password: "demo-password",
  };
  const added = addAccountDraft([previous], "next", "Demo 2");
  assert.equal(added?.kind, "XTREAM");
  assert.equal(added?.server, previous.server);
  assert.equal(added?.username, "");
  assert.equal(added?.password, "");
  assert.equal(added?.connections, "1");
  assert.equal(
    addAccountDraft(Array(50).fill(previous), "next", "Demo 2"),
    null,
  );
});

test("an untouched account requires no write and edits preserve its stored address and UTC precision", () => {
  const current = draftFromAccount({
    ...saved,
    expiresAt: "2030-01-04T12:00:33Z",
  });
  assert.deepEqual(accountChange(current), { kind: "unchanged" });
  assert.deepEqual(accountChange({ ...current, enabled: false }), {
    kind: "update",
    accountId: saved.id,
    input: { label: "Demo", kind: "XTREAM", enabled: false, connections: 2 },
  });
  assert.deepEqual(accountChange({ ...current, expiresLocal: "" }), {
    kind: "update",
    accountId: saved.id,
    input: {
      label: "Demo",
      kind: "XTREAM",
      enabled: true,
      connections: 2,
      expiresAt: null,
    },
  });
});

test("changing account kind requires replacement credentials, and limits are inclusive", () => {
  const current = draftFromAccount(saved);
  assert.equal(accountChange({ ...current, kind: "M3U_URL" }).kind, "invalid");
  const change = accountChange({ ...draft("2"), connections: "50" });
  assert.equal(change.kind, "add");
  for (const connections of ["0", "51", "1.5", ""]) {
    assert.deepEqual(accountChange({ ...draft("2"), connections }), {
      kind: "invalid",
      errorKey: "catalogSources.refusal.accountConnectionsInvalid",
    });
  }
});

test("the local date round-trips to UTC and invalid local dates are rejected", () => {
  const utc = "2030-01-04T12:30:00.000Z";
  assert.equal(localExpirationToUtc(utcToLocalExpiration(utc)), utc);
  assert.equal(localExpirationToUtc("2030-02-31T12:30"), undefined);
  assert.equal(localExpirationToUtc(""), null);
});

test("status covers the three-day boundary, expiry, waiting and usage independently", () => {
  assert.equal(
    accountStatus({ ...saved, expiresAt: "2030-01-05T12:00:01Z" }, now).state,
    "active",
  );
  assert.deepEqual(
    accountStatus({ ...saved, expiresAt: "2030-01-05T12:00:00Z" }, now),
    {
      state: "expiring",
      days: 3,
      activeTransfers: 0,
      waiting: false,
    },
  );
  assert.equal(
    accountStatus({ ...saved, expiresAt: new Date(now).toISOString() }, now)
      .state,
    "expired",
  );
  assert.equal(
    accountStatus({ ...saved, enabled: false }, now).state,
    "disabled",
  );
  assert.equal(
    accountStatus({ ...saved, hasUrl: false }, now).state,
    "missing",
  );
  const transferStatus = {
    activeTransfers: 1,
    cooldownUntil: "2030-01-02T12:01:00Z",
    cooldownReason: "CATALOG_SOURCE_ACCOUNT_PROVIDER_LIMIT",
  };
  assert.deepEqual(accountStatus({ ...saved, transferStatus }, now), {
    state: "expiring",
    days: 2,
    activeTransfers: 1,
    waiting: true,
  });
  assert.equal(
    accountStatus({ ...saved, transferStatus }, now + 60_000).waiting,
    false,
  );
});

test("the summary counts active nonexpired accounts and their slots, plus every occupied slot", () => {
  const accounts = [
    { ...saved, transferStatus: { activeTransfers: 2 } },
    { ...saved, expiresAt: null, connections: 6 },
    {
      ...saved,
      expiresAt: "2030-01-02T11:00:00Z",
      transferStatus: { activeTransfers: 1 },
    },
    { ...saved, enabled: false },
    { ...saved, hasUrl: false },
  ];
  assert.deepEqual(accountSummary(accounts, now), {
    total: 5,
    active: 2,
    expired: 1,
    expiring: 3,
    inUse: 3,
    capacity: 8,
  });
});

test("a rejected row keeps its inputs while successful rows get ids and are skipped on retry", async () => {
  const calls: string[] = [];
  const rows = [draft("1"), draft("2"), draft("3")];
  const result = await saveAccountChanges(rows, async (row) => {
    calls.push(row.key);
    return row.key === "2"
      ? { kind: "failed", errorKey: "catalogSources.refusal.urlInvalid" }
      : {
          kind: "saved",
          account: {
            ...saved,
            kind: "M3U_URL",
            expiresAt: null,
            connections: 1,
            label: row.defaultLabel,
            id: row.key,
          },
        };
  });
  assert.deepEqual(calls, ["1", "2", "3"]);
  assert.equal(result.changed, true);
  assert.equal(result.rows[1].errorKey, "catalogSources.refusal.urlInvalid");
  assert.equal(result.rows[1].url, rows[1].url);
  assert.equal(result.rows[0].url, "");
  assert.equal(result.rows[0].saved?.id, "1");
  assert.equal(result.rows[2].saved?.id, "3");
  calls.length = 0;
  await saveAccountChanges(result.rows, async (row) => {
    calls.push(row.key);
    return { kind: "failed", errorKey: "catalogSources.refusal.urlInvalid" };
  });
  assert.deepEqual(calls, ["2"]);
});

test("an unconfirmed add is never resent and a confirmed removal frees room first", async () => {
  const calls: string[] = [];
  const result = await saveAccountChanges(
    [draft("1"), { ...draftFromAccount(saved), removing: true }],
    async (row, change) => {
      calls.push(change.kind);
      return row.saved
        ? { kind: "removed" }
        : {
            kind: "failed",
            errorKey: "catalogSources.accounts.unconfirmed",
            uncertain: true,
          };
    },
  );
  assert.deepEqual(calls, ["remove", "add"]);
  assert.equal(result.rows.length, 1);
  assert.equal(result.rows[0].url, draft("1").url);
  await saveAccountChanges(result.rows, async () => {
    assert.fail("an unconfirmed request must not be resent");
  });
});

test("a migrated account with no stored address can change other settings", () => {
  const row = draftFromAccount({ ...saved, hasUrl: false });
  assert.deepEqual(accountChange(row), { kind: "unchanged" });
  assert.deepEqual(accountChange({ ...row, enabled: false }), {
    kind: "update",
    accountId: saved.id,
    input: {
      label: saved.label,
      kind: "XTREAM",
      enabled: false,
      connections: 2,
    },
  });
  assert.equal(
    accountChange({ ...row, server: "https://xtream.example.invalid" }).kind,
    "invalid",
  );
});

test("only an untouched new account counts as blank", () => {
  const blank = newAccountDraft("new", "Account 1");
  assert.equal(accountDraftBlank(blank), true);
  for (const changes of [
    { label: "Main" },
    { url: "https://lists.example.test/a.m3u" },
    { server: "https://panel.example.test" },
    { username: "viewer" },
    { password: "secret" },
    { expiresLocal: "2027-01-01T10:00" },
    { connections: "2" },
    { enabled: false },
    { saved },
  ]) {
    assert.equal(
      accountDraftBlank({ ...blank, ...changes }),
      false,
      Object.keys(changes)[0],
    );
  }
});

test("a date alone lasts until the end of that day and keeps a chosen time", () => {
  const blank = newAccountDraft("n", "N");
  const dated = { ...blank, ...expirationWithDate(blank, "2027-02-15") };
  assert.equal(dated.expiresLocal, "2027-02-15T23:59");
  const timed = { ...blank, expiresLocal: "2027-02-15T08:30" };
  // The field empties for a moment while another date is typed over it.
  const retyping = { ...timed, ...expirationWithDate(timed, "") };
  assert.equal(retyping.expiresLocal, "");
  assert.equal(
    expirationWithDate(retyping, "2027-03-01").expiresLocal,
    "2027-03-01T08:30",
  );
  assert.equal(
    expirationWithTime("2027-02-15T23:59", "08:30"),
    "2027-02-15T08:30",
  );
  assert.equal(expirationWithTime("2027-02-15T23:59", ""), "2027-02-15T23:59");
  assert.equal(expirationWithTime("", "08:30"), "");
});

test("a half-typed expiration is refused instead of being saved as no expiration", () => {
  const typed = { ...draft("a"), expiresLocal: "", expiresIncomplete: true };
  const stored = {
    ...draftFromAccount(saved),
    expiresLocal: "",
    expiresIncomplete: true,
  };
  for (const row of [typed, stored]) {
    assert.deepEqual(accountChange(row), {
      kind: "invalid",
      errorKey: "catalogSources.accounts.invalidExpiration",
    });
  }
  assert.equal(
    accountDraftBlank({
      ...newAccountDraft("n", "N"),
      expiresIncomplete: true,
    }),
    false,
  );
});

test("a write that breaks keeps the accounts already saved and is not replayed", async () => {
  const result = await saveAccountChanges(
    [draft("a"), draft("b")],
    async (row) => {
      if (row.key === "b") throw new Error("broken");
      return { kind: "saved", account: { ...saved, id: "saved-a" } };
    },
  );
  assert.equal(result.changed, true);
  assert.equal(result.rows[0].saved?.id, "saved-a");
  assert.equal(result.rows[1].uncertain, true);
});

test("provider limits constrain capacity and blocked or expired accounts cannot be active", () => {
  const account = { ...saved, providerConnections: 1, expiresAt: null };
  assert.equal(accountSummary([account], now).capacity, 1);
  assert.equal(
    accountSummary([{ ...account, providerConnections: 9 }], now).capacity,
    2,
  );
  assert.equal(
    accountStatus({ ...account, providerStatus: "BLOCKED" }, now).state,
    "blocked",
  );
  assert.equal(
    accountSummary([{ ...account, providerStatus: "EXPIRED" }], now).expired,
    1,
  );
});

test("provider expiration warns at three days without becoming a manual override", () => {
  const account = {
    ...saved,
    expiresAt: "2030-01-05T12:00:00Z",
    expiresOrigin: "PROVIDER" as const,
    providerExpiresAt: "2030-01-05T12:00:00Z",
  };
  assert.equal(accountSummary([account], now).expiring, 1);
  assert.equal(accountSummary([account], now - 1).expiring, 0);
  const row = draftFromAccount(account);
  assert.equal(row.expiresLocal, "");
  assert.deepEqual(accountChange(row), { kind: "unchanged" });
});

test("using the provider date clears only the manual override and keeps the configured limit", () => {
  const manual = draftFromAccount({
    ...saved,
    expiresOrigin: "MANUAL",
    providerExpiresAt: "2030-02-05T12:00:00Z",
    providerConnections: 1,
  });
  const change = accountChange({ ...manual, expiresLocal: "" });
  assert.equal(change.kind, "update");
  if (change.kind === "update") {
    assert.equal(change.input.expiresAt, null);
    assert.equal(change.input.connections, saved.connections);
    assert.equal(change.input.xtream, undefined);
  }
});

const fileAnalysis = {
  movies: 1,
  episodes: 2,
  live: 3,
  rejected: 4,
  servers: 1,
  serversCapped: false,
  convertible: true,
  analysisId: "synthetic-analysis",
  reason: null,
};

test("a file draft cannot save before analysis, after cancellation, or for unstaged mixed playlists", () => {
  const row = { ...draft("1"), kind: "M3U_FILE" as const };
  for (const analysis of [
    undefined,
    {
      ...fileAnalysis,
      convertible: false,
      reason: "CATALOG_SOURCE_FILE_NOT_CONVERTIBLE",
      analysisId: null,
    },
    { ...fileAnalysis, analysisId: null },
  ]) {
    assert.equal(
      accountChange({ ...row, fileAnalysis: analysis }).kind,
      "invalid",
    );
  }
});

test("an analyzed file creates or replaces Xtream credentials using only its single-use ID", () => {
  const file = { kind: "M3U_FILE" as const, fileAnalysis };
  const row = { ...newAccountDraft("1", "Demo"), ...file };
  assert.equal(accountDraftBlank(row), false);
  const input = {
    kind: "XTREAM",
    label: "Demo",
    enabled: true,
    connections: 1,
    analysisId: fileAnalysis.analysisId,
  };
  assert.deepEqual(
    accountChange({
      ...row,
      server: "stale",
      username: "stale",
      password: "stale",
      url: "stale",
    }),
    { kind: "add", input },
  );
  assert.deepEqual(
    accountChange({ ...draftFromAccount(saved), replacing: true, ...file }),
    {
      kind: "update",
      accountId: saved.id,
      input: { ...input, connections: 2 },
    },
  );
  assert.equal(addAccountDraft([row], "2", "Demo 2")?.fileAnalysis, undefined);
});

test("switching account kind discards an analyzed file even on switching back", () => {
  const file = {
    ...draftFromAccount(saved),
    kind: "M3U_FILE" as const,
    fileAnalysis,
  };
  for (const kind of ["M3U_URL", "XTREAM"] as const) {
    const switched = { ...file, ...accountKindPatch(file, kind) };
    assert.equal(switched.fileAnalysis, undefined);
    const back = { ...switched, ...accountKindPatch(switched, "M3U_FILE") };
    assert.equal(accountChange(back).kind, "invalid");
  }
});

test("a staged mixed playlist saves only its opaque FILE ticket", () => {
  const row = {
    ...newAccountDraft("1", "Demo"),
    kind: "M3U_FILE" as const,
    fileAnalysis: { ...fileAnalysis, convertible: false, reason: null },
  };
  assert.deepEqual(accountChange(row), {
    kind: "add",
    input: {
      label: "Demo",
      kind: "FILE",
      enabled: true,
      connections: 1,
      analysisId: fileAnalysis.analysisId,
    },
  });
});

test("FILE edits retain the current version until a new ticket is available", () => {
  const file = { ...saved, kind: "FILE" as const };
  const draft = draftFromAccount(file);
  assert.deepEqual(accountChange(draft), { kind: "unchanged" });
  assert.equal(accountFilePending(draft), false);
  const replacing = { ...draft, replacing: true };
  assert.equal(accountFilePending(replacing), true);
  assert.equal(accountChange(replacing).kind, "invalid");
  const change = accountChange({
    ...replacing,
    fileAnalysis: { ...fileAnalysis, convertible: false },
  });
  assert.equal(change.kind, "update");
  if (change.kind === "update") {
    assert.equal(change.input.kind, "FILE");
    assert.equal(change.input.analysisId, fileAnalysis.analysisId);
  }
  assert.equal(
    accountFilePending(draftFromAccount({ ...file, hasUrl: false })),
    true,
  );
});
