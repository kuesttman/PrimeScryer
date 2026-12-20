import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import en from "../i18n/locales/en.ts";
import {
  CATALOG_COMPARE_REASON_KEYS,
  CATALOG_EVIDENCE_KEYS,
  CATALOG_SOURCE_REASON_ERROR_CODES,
  CATALOG_SOURCE_REFUSAL_KEYS,
  catalogCompareReasonText,
  catalogComparisonCursorRefused,
  catalogEvidenceText,
  catalogSourceErrorMessage,
  catalogSourcePageCursorRefused,
  catalogSourceReasonText,
  catalogSourceRefusalKey,
} from "./catalog-source-error-message.ts";

const dictionary = en as Record<string, string>;
const t = (key: string) => dictionary[key] ?? key;

function refusal(message: string, extensions: Record<string, unknown>) {
  return { graphQLErrors: [{ message, extensions }] };
}

/**
 * The codes of one canonical list of the server's catalog sources module
 * (`ALL` by default). Each name in the list is resolved to its constant,
 * which may be written over several lines, so a constant this reader cannot
 * resolve fails the test instead of going unseen.
 */
function serverCodes(list = "ALL"): string[] {
  const source = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/catalog_sources/refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  const constants = new Map(
    [...source.matchAll(/pub const (\w+)\s*:\s*&str\s*=\s*"([^"]+)"\s*;/g)].map(
      (match) => [match[1], match[2]] as const,
    ),
  );
  const listMatch = new RegExp(
    `pub const ${list}\\s*:\\s*&\\[&str\\]\\s*=\\s*&\\[([^\\]]*)\\]`,
  ).exec(source);
  assert.ok(listMatch, `refusal.rs has no ${list} list`);
  const names = listMatch[1]
    .replace(/\/\/[^\n]*/g, "")
    .split(",")
    .map((name) => name.trim())
    .filter((name) => name !== "");
  const unresolved = names.filter((name) => !constants.has(name));
  assert.deepEqual(
    unresolved,
    [],
    "names in the list without a readable constant",
  );
  return names.map((name) => constants.get(name) as string);
}

/** Codes that describe the list or a comparison row, never a refusal. */
const NOT_A_REFUSAL = /^CATALOG_SOURCE_(ENTRY|COMPARE|EVIDENCE)_/;

test("every refusal and failure code the server can name has a translation", () => {
  const codes = serverCodes();
  assert.equal(new Set(codes).size, codes.length, "ALL repeats a code");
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

test("a source that is not found is translated under NOT_FOUND", () => {
  const error = refusal("not found: no catalog source has this id", {
    code: "NOT_FOUND",
    reason: "CATALOG_SOURCE_NOT_FOUND",
  });

  assert.equal(
    catalogSourceRefusalKey(error),
    "catalogSources.refusal.notFound",
  );
  assert.equal(
    catalogSourceErrorMessage(error, t, "Save failed"),
    dictionary["catalogSources.refusal.notFound"],
  );
});

test("a reason is only read under the error code it travels with", () => {
  const notFoundAsValidation = refusal("validation: no catalog source", {
    code: "VALIDATION_ERROR",
    reason: "CATALOG_SOURCE_NOT_FOUND",
  });
  const validationAsNotFound = refusal("not found: Harbor lights", {
    code: "NOT_FOUND",
    reason: "CATALOG_SOURCE_NAME_TAKEN",
  });

  assert.equal(catalogSourceRefusalKey(notFoundAsValidation), null);
  assert.equal(catalogSourceRefusalKey(validationAsNotFound), null);
});

test("every reason sent under another error code is one the map translates", () => {
  const unknown = Object.keys(CATALOG_SOURCE_REASON_ERROR_CODES).filter(
    (reason) => !Object.hasOwn(CATALOG_SOURCE_REFUSAL_KEYS, reason),
  );
  assert.deepEqual(unknown, []);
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

test("a refused page cursor is told apart from other refusals", () => {
  for (const reason of [
    "CATALOG_SOURCE_PAGE_CURSOR_INVALID",
    "CATALOG_SOURCE_PAGE_CURSOR_STALE",
  ]) {
    assert.equal(
      catalogSourcePageCursorRefused(
        refusal("validation: cursor", { code: "VALIDATION_ERROR", reason }),
      ),
      true,
      reason,
    );
  }
  assert.equal(
    catalogSourcePageCursorRefused(
      refusal("validation: name", {
        code: "VALIDATION_ERROR",
        reason: "CATALOG_SOURCE_NAME_TAKEN",
      }),
    ),
    false,
  );
  assert.equal(catalogSourcePageCursorRefused({}), false);
});

test("every comparison reason the server can write has a translation", () => {
  assert.deepEqual(
    Object.keys(CATALOG_COMPARE_REASON_KEYS).sort(),
    serverCodes("COMPARE_REASONS").sort(),
  );
});

test("every candidate evidence the server can write has a translation", () => {
  assert.deepEqual(
    Object.keys(CATALOG_EVIDENCE_KEYS).sort(),
    serverCodes("EVIDENCE").sort(),
  );
});

test("the comparison lists hold every reason and evidence code the server names", () => {
  const all = serverCodes();
  const compare = all.filter((code) =>
    code.startsWith("CATALOG_SOURCE_COMPARE_"),
  );
  const evidence = all.filter((code) =>
    code.startsWith("CATALOG_SOURCE_EVIDENCE_"),
  );
  assert.deepEqual(
    compare.sort(),
    Object.keys(CATALOG_COMPARE_REASON_KEYS).sort(),
  );
  assert.deepEqual(evidence.sort(), Object.keys(CATALOG_EVIDENCE_KEYS).sort());
});

test("every comparison label key exists in English", () => {
  const missing = [
    ...Object.values(CATALOG_COMPARE_REASON_KEYS),
    ...Object.values(CATALOG_EVIDENCE_KEYS),
  ].filter((key) => !dictionary[key]?.trim());
  assert.deepEqual(missing, []);
});

test("a known reason and evidence are translated, and unknown ones stay as the code", () => {
  assert.equal(
    catalogCompareReasonText("CATALOG_SOURCE_COMPARE_AMBIGUOUS", t),
    dictionary["catalogComparison.reason.ambiguous"],
  );
  assert.equal(
    catalogEvidenceText("CATALOG_SOURCE_EVIDENCE_IMDB", t),
    dictionary["catalogComparison.evidence.imdb"],
  );
  assert.equal(
    catalogCompareReasonText("CATALOG_SOURCE_COMPARE_SOMETHING_NEW", t),
    "CATALOG_SOURCE_COMPARE_SOMETHING_NEW",
  );
  assert.equal(
    catalogEvidenceText("CATALOG_SOURCE_EVIDENCE_SOMETHING_NEW", t),
    "CATALOG_SOURCE_EVIDENCE_SOMETHING_NEW",
  );
});

test("a refused comparison cursor starts the view over, and other refusals do not", () => {
  for (const reason of [
    "CATALOG_COMPARISON_CURSOR_STALE",
    "CATALOG_SOURCE_PAGE_CURSOR_INVALID",
    "CATALOG_SOURCE_PAGE_CURSOR_STALE",
  ]) {
    assert.equal(
      catalogComparisonCursorRefused(
        refusal("validation: cursor", { code: "VALIDATION_ERROR", reason }),
      ),
      true,
      reason,
    );
  }
  assert.equal(
    catalogComparisonCursorRefused(
      refusal("validation: offer", {
        code: "VALIDATION_ERROR",
        reason: "CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE",
      }),
    ),
    false,
  );
  assert.equal(
    catalogComparisonCursorRefused(
      refusal("not found", {
        code: "NOT_FOUND",
        reason: "CATALOG_COMPARISON_CURSOR_STALE",
      }),
    ),
    false,
    "only under the error code it travels with",
  );
  assert.equal(catalogComparisonCursorRefused({}), false);
});
