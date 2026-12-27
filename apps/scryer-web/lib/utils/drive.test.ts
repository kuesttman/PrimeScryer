import assert from "node:assert/strict";
import test from "node:test";

import {
  DRIVE_MAX_KEY_FILE_BYTES,
  DRIVE_MAX_UPLOAD_FILES,
  appendDrivePage,
  driveAccountStatus,
  uploadDriveKeys,
} from "./drive.ts";

function keyFile(name: string, text = "{}", size = text.length) {
  const file = {
    name,
    size,
    reads: 0,
    text: async () => {
      file.reads += 1;
      return text;
    },
  };
  return file;
}

test("an account is untested, working or failing by its last test", () => {
  const base = { lastTestedAt: null, lastTestReason: null };
  assert.equal(driveAccountStatus(base), "untested");
  assert.equal(
    driveAccountStatus({ ...base, lastTestedAt: "2026-01-01T00:00:00Z" }),
    "ok",
  );
  assert.equal(
    driveAccountStatus({
      lastTestedAt: "2026-01-01T00:00:00Z",
      lastTestReason: "DRIVE_AUTH_FAILED",
    }),
    "failed",
  );
});

test("an upload answers one row per file, in order, without the key text", async () => {
  const secret = "PRIVATE-KEY-MATERIAL";
  const sent: string[][] = [];
  const rows = await uploadDriveKeys(
    [
      keyFile("a.json", secret),
      keyFile("big.json", "x", DRIVE_MAX_KEY_FILE_BYTES + 1),
      keyFile("c.json", secret),
    ],
    async (texts) => {
      sent.push(texts);
      return [
        {
          status: "ACCEPTED",
          email: "bot@example.iam.gserviceaccount.com",
          reason: null,
        },
        { status: "INVALID", email: null, reason: "DRIVE_CREDENTIAL_INVALID" },
      ];
    },
  );

  assert.deepEqual(sent, [[secret, secret]]);
  assert.deepEqual(rows, {
    kind: "done",
    rows: [
      {
        fileName: "a.json",
        status: "ACCEPTED",
        email: "bot@example.iam.gserviceaccount.com",
        reason: null,
      },
      {
        fileName: "big.json",
        status: "INVALID",
        email: null,
        reason: "DRIVE_KEY_FILE_TOO_LARGE",
      },
      {
        fileName: "c.json",
        status: "INVALID",
        email: null,
        reason: "DRIVE_CREDENTIAL_INVALID",
      },
    ],
  });
  assert.equal(JSON.stringify(rows).includes(secret), false);
});

test("too many files are refused before any of them is read", async () => {
  const files = Array.from({ length: DRIVE_MAX_UPLOAD_FILES + 1 }, (_, index) =>
    keyFile(`${index}.json`),
  );
  const outcome = await uploadDriveKeys(files, async () => {
    throw new Error("must not send");
  });
  assert.deepEqual(outcome, {
    kind: "refused",
    reason: "DRIVE_UPLOAD_TOO_MANY_FILES",
  });
  assert.equal(
    files.reduce((total, file) => total + file.reads, 0),
    0,
  );
});

test("files that are all too large send nothing", async () => {
  const outcome = await uploadDriveKeys(
    [keyFile("big.json", "x", DRIVE_MAX_KEY_FILE_BYTES + 1)],
    async () => {
      throw new Error("must not send");
    },
  );
  assert.equal(outcome.kind, "done");
});

test("a request that fails hands back the error, not rows", async () => {
  const error = new Error("boom");
  const outcome = await uploadDriveKeys([keyFile("a.json")], async () => {
    throw error;
  });
  assert.deepEqual(outcome, { kind: "failed", error });
});

test("a further page is added after the items already shown, once each", () => {
  const first = appendDrivePage([], [{ id: "1" }, { id: "2" }]);
  assert.deepEqual(appendDrivePage(first, [{ id: "2" }, { id: "3" }]), [
    { id: "1" },
    { id: "2" },
    { id: "3" },
  ]);
});
