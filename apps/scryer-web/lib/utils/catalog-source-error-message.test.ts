import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import en from "../i18n/locales/en.ts";
import {
  CATALOG_SOURCE_REFUSAL_KEYS,
  catalogSourceErrorMessage,
  catalogSourceReasonText,
  catalogSourceRefusalKey,
} from "./catalog-source-error-message.ts";

const dictionary = en as Record<string, string>;
const t = (key: string) => dictionary[key] ?? key;

function refusal(message: string, extensions: Record<string, unknown>) {
  return { graphQLErrors: [{ message, extensions }] };
}

/** Every code the server's catalog sources module can name. */
function serverCodes(): string[] {
  const source = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/catalog_sources/refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  return [
    ...source.matchAll(/pub const \w+: &str = "(CATALOG_[A-Z0-9_]+)";/g),
  ].map((match) => match[1]);
}

/** Codes that describe the list or a comparison row, never a refusal. */
const NOT_A_REFUSAL = /^CATALOG_SOURCE_(ENTRY|COMPARE|EVIDENCE)_/;

test("every refusal and failure code the server can name has a translation", () => {
  const codes = serverCodes();
  assert.ok(codes.length > 50, `only found ${codes.length} server codes`);
  const expected = codes.filter((code) => !NOT_A_REFUSAL.test(code)).sort();
  assert.deepEqual(Object.keys(CATALOG_SOURCE_REFUSAL_KEYS).sort(), expected);
});

test("every translation key the map names exists in English", () => {
  const missing = Object.values(CATALOG_SOURCE_REFUSAL_KEYS).filter(
    (key) => !dictionary[key]?.trim(),
  );
  assert.deepEqual(missing, []);
});

test("a named refusal is shown in translation, whatever the server's sentence says", () => {
  const error = refusal("validation: Harbor lights is taken twice", {
    code: "VALIDATION_ERROR",
    reason: "CATALOG_SOURCE_NAME_TAKEN",
  });

  assert.equal(
    catalogSourceRefusalKey(error),
    "catalogSources.refusal.nameTaken",
  );
  assert.equal(
    catalogSourceErrorMessage(error, t, "Save failed"),
    dictionary["catalogSources.refusal.nameTaken"],
  );
});

test("a code this client does not know falls back to the server's sentence", () => {
  const error = refusal("validation: the list keeps a new condition", {
    code: "VALIDATION_ERROR",
    reason: "CATALOG_SOURCE_SOMETHING_NEW",
  });

  assert.equal(catalogSourceRefusalKey(error), null);
  assert.equal(
    catalogSourceErrorMessage(error, t, "Save failed"),
    "the list keeps a new condition",
  );
});

test("a reason on another kind of error is not read as a catalog refusal", () => {
  const error = refusal("validation: that address is not allowed", {
    code: "PUBLIC_URL_REJECTED",
    reason: "CATALOG_SOURCE_NAME_TAKEN",
  });

  assert.equal(catalogSourceRefusalKey(error), null);
});

test("a failure without a sentence shows the fallback", () => {
  assert.equal(catalogSourceErrorMessage({}, t, "Save failed"), "Save failed");
});

test("a stored failure code is translated, and an unknown one stays as the code", () => {
  assert.equal(
    catalogSourceReasonText("CATALOG_SOURCE_FETCH_TIMEOUT", t),
    dictionary["catalogSources.refusal.fetchTimeout"],
  );
  assert.equal(
    catalogSourceReasonText("CATALOG_SOURCE_SOMETHING_NEW", t),
    "CATALOG_SOURCE_SOMETHING_NEW",
  );
});
