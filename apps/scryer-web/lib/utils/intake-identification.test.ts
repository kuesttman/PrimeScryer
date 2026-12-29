import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { decisionTagForCode } from "./decision-tags.ts";
import { intakeReasonKey } from "./intake-refusal-keys.ts";
import {
  compareIntakeFile,
  createIntakeRequestGuard,
  intakeCorrectionRefresh,
  intakeGroupLinkKey,
  readIntakePages,
} from "./intake-identification.ts";
import { t } from "../i18n/index.ts";
import { userFacingGraphQlErrorMessage } from "../graphql/error-message.ts";
import { intakePlanItemsQuery } from "../graphql/intake.ts";
import ptBR from "../i18n/locales/pt_BR.ts";

test("every server intake reason resolves to a translated key", () => {
  const rust = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/intake/refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  const codes = new Map(
    [...rust.matchAll(/pub const (\w+): &str = "(INTAKE_\w+)";/g)].map(
      ([, name, code]) => [name, code],
    ),
  );
  const all = rust.split("pub const ALL:")[1].split("];")[0];
  const names = [...all.matchAll(/\(\s*([A-Z][A-Z_]+),/g)].map(
    ([, name]) => name,
  );
  assert.equal(names.length, codes.size);
  for (const name of names) {
    const code = codes.get(name)!;
    const key = intakeReasonKey(code);
    assert.ok(key, code);
    assert.notEqual(t(key, "en"), key);
  }
  assert.equal(intakeReasonKey("INTAKE_UNKNOWN"), undefined);
});

test("known intake errors hide the server sentence and unknown codes use it", () => {
  const message = (reason: string) =>
    userFacingGraphQlErrorMessage(
      {
        graphQLErrors: [
          {
            message: "Synthetic server sentence.",
            extensions: { code: "VALIDATION_ERROR", reason },
          },
        ],
      },
      "Fallback",
      (key) => key,
    );
  assert.equal(message("INTAKE_GROUP_VERSION"), "intake.refusal.groupVersion");
  assert.equal(message("INTAKE_UNRECOGNIZED"), "Synthetic server sentence.");
});

test("intake dispositions use localized PSC-171 tags with symbols", () => {
  for (const decision of [
    "NEW_TITLE",
    "NEW_SEASON",
    "NEW_EPISODE",
    "ADDITIONAL_VERSION",
    "IDENTICAL",
    "ALREADY_PRESENT",
    "KEEP",
  ]) {
    const tag = decisionTagForCode(decision);
    assert.ok(tag.key, decision);
    assert.notEqual(t(tag.key, "en"), tag.key);
    assert.notEqual(tag.symbol, "question");
  }
});

test("a late batch or group response cannot replace the newest one", async () => {
  const requests = createIntakeRequestGuard();
  const old = Promise.withResolvers<string>();
  const fresh = Promise.withResolvers<string>();
  let shown: string | undefined;
  async function read(response: Promise<string>) {
    const latest = requests.begin();
    const value = await response;
    if (latest()) shown = value;
  }
  const first = read(old.promise);
  const second = read(fresh.promise);
  fresh.resolve("batch B / group 2");
  await second;
  old.resolve("batch A / group 1");
  await first;
  assert.equal(shown, "batch B / group 2");

  const cancelled = Promise.withResolvers<string>();
  const third = read(cancelled.promise);
  requests.invalidate();
  cancelled.resolve("closed group");
  await third;
  assert.equal(shown, "batch B / group 2");
});

test("before and after use the intake and Drive folders and keep names separate", () => {
  const file = {
    sourceName: "Sample.mkv",
    sourcePath: "Sub/Sample.mkv",
    decision: "NEW_EPISODE",
    pair: null,
  };
  assert.deepEqual(
    compareIntakeFile(
      {
        ...file,
        destination: { name: "Sample S01E01.mkv", relativePath: "Season 1" },
      },
      "Inbox",
      "Shared/Shows",
    ),
    {
      before: { name: "Sample.mkv", folder: "Inbox/Sub" },
      after: { name: "Sample S01E01.mkv", folder: "Shared/Shows/Season 1" },
      compared: null,
    },
  );
  assert.deepEqual(
    compareIntakeFile(
      { ...file, sourcePath: "Sample.mkv", destination: null },
      "Inbox",
    ),
    {
      before: { name: "Sample.mkv", folder: "Inbox" },
      after: null,
      compared: null,
    },
  );
});

const restore = { id: "corrected-group", pages: 3 };
const versionConflict = {
  graphQLErrors: [
    {
      extensions: { code: "VALIDATION_ERROR", reason: "INTAKE_GROUP_VERSION" },
    },
  ],
};

for (const [name, outcome, conflict] of [
  ["an accepted correction", { ok: true }, false],
  ["a version conflict", { ok: false, error: versionConflict }, true],
] as const) {
  test(`${name} restores the group and the depth from the new snapshot`, async () => {
    const reload = intakeCorrectionRefresh(restore, outcome);
    assert.deepEqual(reload, { restore, conflict });
    const cursors: (string | null)[] = [];
    const page = await readIntakePages(
      async (after) => {
        cursors.push(after);
        return {
          items: [{ id: after ?? restore.id }],
          nextCursor: `new-${cursors.length}`,
        };
      },
      null,
      reload.restore.pages,
      () => true,
    );
    assert.deepEqual(cursors, [null, "new-1", "new-2"]);
    assert.deepEqual(page, {
      items: [{ id: restore.id }, { id: "new-1" }, { id: "new-2" }],
      nextCursor: "new-3",
      pages: 3,
    });
  });
}

test("correction copy describes preserving the current value and reports the active link", () => {
  assert.equal(ptBR["intake.plan.keepCurrent"], "Manter o atual");
  assert.equal(ptBR["intake.plan.catalogTitle"], "Título na biblioteca");
  assert.equal(
    ptBR["intake.plan.chooseTitleKind"],
    "Escolha o tipo para buscar o título",
  );
  for (const [titleId, message] of [
    ["title-1", "Vinculado"],
    [null, "Sem vínculo"],
  ] as const) {
    const key = intakeGroupLinkKey(titleId);
    assert.equal(ptBR[key], message);
  }
});

test("a rejected correction that can be edited keeps its dialog", () => {
  const outcome = { ok: false, error: new Error("synthetic failure") } as const;
  assert.equal(intakeCorrectionRefresh(restore, outcome), null);
});

test("comparison decisions request the existing path and display its name and folder separately", () => {
  assert.match(intakePlanItemsQuery, /\bpair\s*\{\s*mediaFileId\s+path\s*\}/);
  for (const decision of [
    "IDENTICAL",
    "ADDITIONAL_VERSION",
    "ALREADY_PRESENT",
  ]) {
    const file = {
      sourceName: "Incoming.mkv",
      sourcePath: "Incoming.mkv",
      destination: null,
      decision,
      pair: { mediaFileId: "file-1", path: "/library/Example/Existing.mkv" },
    };
    const compared = compareIntakeFile(file, "Inbox").compared;
    assert.deepEqual(compared, {
      name: "Existing.mkv",
      folder: "/library/Example",
    });
    // Without a catalog ID the pair is another file of the same intake folder.
    assert.deepEqual(
      compareIntakeFile(
        { ...file, pair: { mediaFileId: null, path: "ep01.mkv" } },
        "Inbox",
      ).compared,
      { name: "ep01.mkv", folder: "Inbox" },
    );
    assert.equal(
      compareIntakeFile({ ...file, pair: null }, "Inbox").compared,
      null,
    );
    assert.equal(
      compareIntakeFile({ ...file, decision: "KEEP" }, "Inbox").compared,
      null,
    );
  }
});
