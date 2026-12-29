import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { decisionTagForCode } from "./decision-tags.ts";
import { intakeReasonKey } from "./intake-refusal-keys.ts";
import {
  compareIntakeFile,
  createIntakeRequestGuard,
} from "./intake-identification.ts";
import { t } from "../i18n/index.ts";
import { userFacingGraphQlErrorMessage } from "../graphql/error-message.ts";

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
  const file = { sourceName: "Sample.mkv", sourcePath: "Sub/Sample.mkv" };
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
    },
  );
  assert.deepEqual(
    compareIntakeFile(
      { ...file, sourcePath: "Sample.mkv", destination: null },
      "Inbox",
    ),
    { before: { name: "Sample.mkv", folder: "Inbox" }, after: null },
  );
});
