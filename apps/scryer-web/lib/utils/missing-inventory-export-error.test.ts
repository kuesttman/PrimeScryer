import assert from "node:assert/strict";
import test from "node:test";

import { missingInventoryExportErrorMessage } from "./missing-inventory-export-error.ts";

const t = (key: string) => `translated:${key}`;

function refusal(reason: string, error: string) {
  return Response.json({ reason, error }, { status: 403 });
}

test("translates an export refusal by its code", async () => {
  assert.equal(
    await missingInventoryExportErrorMessage(
      refusal(
        "AUTHORIZATION_LIBRARY_ACCESS_DENIED",
        "different server wording",
      ),
      t,
    ),
    "translated:status.permissionDenied",
  );
  assert.equal(
    await missingInventoryExportErrorMessage(
      refusal(
        "HTTP_MISSING_EXPORT_REQUEST_INVALID",
        "different server wording",
      ),
      t,
    ),
    "translated:missingInventory.exportInvalid",
  );
});

test("falls back to an unknown coded refusal's message or a translated generic error", async () => {
  assert.equal(
    await missingInventoryExportErrorMessage(
      refusal("OTHER", "Server message"),
      t,
    ),
    "Server message",
  );
  assert.equal(
    await missingInventoryExportErrorMessage(
      new Response("Bad gateway", { status: 502 }),
      t,
    ),
    "translated:missingInventory.exportFailed",
  );
});

test("translates an export refused because both slots are busy", async () => {
  assert.equal(
    await missingInventoryExportErrorMessage(
      Response.json(
        { reason: "HTTP_MISSING_EXPORT_BUSY", error: "Server message" },
        { status: 429 },
      ),
      t,
    ),
    "translated:missingInventory.exportBusy",
  );
});
