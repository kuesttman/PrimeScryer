import assert from "node:assert/strict";
import test from "node:test";

import type { ListedSource } from "../graphql/source-list.ts";
import { canAccessSettingsSection } from "./routes.ts";
import { utcToLocalExpiration } from "./catalog-source-accounts.ts";
import {
  isListedSourceGone,
  LISTED_SOURCE_KINDS,
  listedSourceHintKey,
  listedSourceName,
  listedSourceTag,
  sourceListErrorMessage,
  sourceProgramDraft,
  sourceProgramInput,
} from "./source-list.ts";

const t = (key: string) => key;
const source: ListedSource = {
  id: "PLAYLIST:a",
  kind: "PLAYLIST",
  name: "Playlist A",
  account: null,
  enabled: true,
  state: "READY",
  validUntil: null,
  daysLeft: null,
  serverId: null,
};

function refusal(code: string, reason: string) {
  return { graphQLErrors: [{ message: "", extensions: { code, reason } }] };
}

test("each state has a tag, and a source that is off says only that", () => {
  assert.equal(listedSourceTag(source)?.key, "sourceList.ready");
  assert.equal(listedSourceTag({ ...source, enabled: false }), null);
  assert.deepEqual(
    listedSourceTag({ ...source, state: "EXPIRING", daysLeft: 2 }),
    {
      key: "catalogSources.accounts.expiring",
      tone: "warning",
      symbol: "alert",
      count: 2,
    },
  );
  for (const state of ["EXPIRED", "NO_PROGRAM", "ERROR"] as const)
    assert.ok(listedSourceTag({ ...source, enabled: false, state }), state);
});

test("a source without a program says what is missing", () => {
  const idle = { ...source, state: "NO_PROGRAM" } as const;
  assert.equal(listedSourceHintKey(source), null);
  assert.equal(
    listedSourceHintKey({ ...idle, kind: "TELEGRAM" }),
    "sourceList.hint.unused",
  );
  assert.equal(
    listedSourceHintKey({ ...idle, kind: "PROGRAM" }),
    "sourceList.hint.noServer",
  );
  assert.equal(
    listedSourceHintKey({ ...idle, kind: "PROGRAM", serverId: "server-a" }),
    "sourceList.hint.silent",
  );
});

test("names fall back to the kind and tell accounts apart", () => {
  assert.equal(
    listedSourceName({ ...source, account: "Account 1" }, t),
    "Playlist A · Account 1",
  );
  assert.equal(
    listedSourceName({ ...source, kind: "TELEGRAM", name: null }, t),
    "settings.telegram",
  );
});

test("every kind the list shows links to a page its viewer may open", () => {
  // The server lists these three only for who manages catalog settings.
  const catalog = ["DOWNLOAD_SERVICE", "PLAYLIST", "TELEGRAM"];
  for (const [kind, { section }] of Object.entries(LISTED_SOURCE_KINDS)) {
    if (!section) continue;
    assert.ok(
      canAccessSettingsSection(
        section,
        false,
        false,
        true,
        catalog.includes(kind),
      ),
      kind,
    );
  }
});

test("a program keeps its saved time until its date changes", () => {
  const validUntil = "2030-05-10T12:34:56.000Z";
  const saved: ListedSource = {
    ...source,
    kind: "PROGRAM",
    validUntil,
    serverId: "server-a",
  };
  const draft = sourceProgramDraft(saved);
  assert.deepEqual(sourceProgramInput({ ...draft, name: " B " }, saved), {
    name: "B",
    enabled: true,
    validUntil,
    serverId: "server-a",
  });
  const moved = sourceProgramInput(
    { ...draft, validDate: "2031-01-02" },
    saved,
  );
  assert.equal(
    utcToLocalExpiration(moved?.validUntil ?? null),
    "2031-01-02T23:59",
  );
  assert.equal(
    sourceProgramInput({ ...draft, validDate: "", serverId: "" }, saved)
      ?.validUntil,
    null,
  );
  assert.equal(sourceProgramInput({ ...draft, validDate: "x" }, saved), null);
});

test("refusals are told apart by their code", () => {
  const gone = refusal("NOT_FOUND", "SOURCE_LIST_NOT_FOUND");
  assert.ok(isListedSourceGone(gone));
  assert.equal(
    sourceListErrorMessage(gone, "fallback", t),
    "error.reason.SOURCE_LIST_NOT_FOUND",
  );
  assert.equal(
    sourceListErrorMessage(
      refusal("VALIDATION_ERROR", "SOURCE_LIST_PROGRAM_LIMIT"),
      "fallback",
      t,
    ),
    "error.reason.SOURCE_LIST_PROGRAM_LIMIT",
  );
  assert.ok(!isListedSourceGone(refusal("NOT_FOUND", "OTHER")));
});
