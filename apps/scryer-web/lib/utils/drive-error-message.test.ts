import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { userFacingGraphQlErrorMessage } from "../graphql/error-message.ts";
import en from "../i18n/locales/en.ts";
import { driveReasonText, isDriveAccessDenied } from "./drive-error-message.ts";
import { DRIVE_REFUSAL_KEYS } from "./drive-refusal-keys.ts";

/** The names listed in `ALL` of refusal.rs, resolved to their codes. */
function serverCodes(): string[] {
  const source = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/drive_connections/refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  const constants = new Map(
    [...source.matchAll(/pub const (\w+): &str = "(DRIVE_\w+)";/g)].map(
      (match) => [match[1], match[2]],
    ),
  );
  return [...constants.values()];
}

test("every Drive code of the server has its own translation key", () => {
  const codes = serverCodes();
  assert.ok(codes.length > 30);
  assert.deepEqual(Object.keys(DRIVE_REFUSAL_KEYS).sort(), [...codes].sort());
  for (const key of Object.values(DRIVE_REFUSAL_KEYS)) {
    assert.ok(Object.hasOwn(en, key), `${key} has no English copy`);
  }
});

function refusal(reason: string, code: string) {
  return {
    graphQLErrors: [{ message: "reworded", extensions: { code, reason } }],
  };
}

test("a refusal is said by its code, whatever the server sentence", () => {
  for (const [reason, code] of [
    ["DRIVE_ACCOUNT_IN_USE", "VALIDATION_ERROR"],
    ["DRIVE_ACCOUNT_NOT_FOUND", "NOT_FOUND"],
    ["DRIVE_OAUTH_ACCOUNT_CHANGED", "VALIDATION_ERROR"],
    ["DRIVE_OAUTH_ACCOUNT_KIND", "VALIDATION_ERROR"],
  ]) {
    assert.equal(
      userFacingGraphQlErrorMessage(refusal(reason, code), "fallback"),
      en[DRIVE_REFUSAL_KEYS[reason]],
    );
  }
});

test("a stored code this client does not know is shown as itself", () => {
  assert.equal(
    driveReasonText("DRIVE_FROM_THE_FUTURE", (key) => key),
    "DRIVE_FROM_THE_FUTURE",
  );
  assert.equal(
    driveReasonText("DRIVE_AUTH_FAILED", (key) => key),
    "error.reason.DRIVE_AUTH_FAILED",
  );
});

test("a missing permission is told by the error code", () => {
  assert.equal(isDriveAccessDenied(refusal("X", "UNAUTHORIZED")), true);
  assert.equal(isDriveAccessDenied(new Error("unauthorized")), false);
});

test("write authorization conflicts and refusals have distinct translated reasons", () => {
  const codes = ["DRIVE_WRITE_REVISION_CONFLICT", "DRIVE_WRITE_DISABLED"];
  for (const code of codes) {
    assert.equal(DRIVE_REFUSAL_KEYS[code], `error.reason.${code}`);
    assert.ok(Object.hasOwn(en, DRIVE_REFUSAL_KEYS[code]));
  }
});
