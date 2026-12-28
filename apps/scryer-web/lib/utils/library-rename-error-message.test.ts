import assert from "node:assert/strict";
import test from "node:test";

import en from "../i18n/locales/en.ts";
import * as rename from "./library-rename-error-message.ts";

const dictionary: Record<string, string> = en;
const t = (key: string) => dictionary[key] ?? key;
const fallback = "Could not save";

function refusal(message: string, reason?: string) {
  return {
    graphQLErrors: [
      { message, extensions: { code: "VALIDATION_ERROR", reason } },
    ],
  };
}

test("the validation reason translates an invalid chosen name", () => {
  const key = "error.reason.LIBRARY_RENAME_CHOSEN_NAME_INVALID";
  assert.ok(dictionary[key]);
  assert.equal(
    rename.libraryRenameErrorMessage(
      refusal(
        "validation: generic wording",
        "LIBRARY_RENAME_CHOSEN_NAME_INVALID",
      ),
      t,
      fallback,
    ),
    dictionary[key],
  );
});

test("the folder refusal translates the reason code returned in the payload", () => {
  const key = "error.reason.LIBRARY_RENAME_FOLDER_NAME_UNCLEAR";
  assert.ok(dictionary[key]);
  assert.equal(
    rename.libraryRenameErrorMessage(
      null,
      t,
      fallback,
      "LIBRARY_RENAME_FOLDER_NAME_UNCLEAR",
    ),
    dictionary[key],
  );
});

test("an unknown reason preserves the server sentence when available", () => {
  assert.equal(
    rename.libraryRenameErrorMessage(
      refusal("validation: the title changed", "LIBRARY_RENAME_FUTURE_REASON"),
      t,
      fallback,
    ),
    "the title changed",
  );
  assert.equal(
    rename.libraryRenameErrorMessage(
      null,
      t,
      fallback,
      "LIBRARY_RENAME_FUTURE_REASON",
    ),
    fallback,
  );
});

test("a sentence containing a code does not count as a refusal reason", () => {
  const message = "LIBRARY_RENAME_CHOSEN_NAME_INVALID";
  assert.equal(
    rename.libraryRenameErrorMessage(refusal(message), t, fallback),
    message,
  );
});

test("refusals returned in the folder pin payload are translated", () => {
  for (const reason of [
    "LIBRARY_RENAME_ALREADY_RUNNING",
    "LIBRARY_RENAME_NAMING_TARGET_CHANGED",
  ]) {
    const key = `error.reason.${reason}`;
    assert.ok(dictionary[key], key);
    assert.equal(
      rename.libraryRenameErrorMessage(null, t, fallback, reason),
      dictionary[key],
    );
  }
});
