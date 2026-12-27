import assert from "node:assert/strict";
import test from "node:test";

import {
  DRIVE_MAX_KEY_FILE_BYTES,
  DRIVE_MAX_UPLOAD_FILES,
  appendDrivePage,
  createCoalescedRun,
  driveAccountStatus,
  driveListingAnswered,
  driveListingAsked,
  driveLoadAnswered,
  driveOAuthClientInput,
  runThenReload,
  settleDriveAction,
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

test("a revoked Google account calls for reconnection", () => {
  assert.equal(
    driveAccountStatus({
      lastTestedAt: "2026-01-02T03:04:05Z",
      lastTestReason: "DRIVE_OAUTH_REVOKED",
    }),
    "revoked",
  );
});

test("the OAuth form passes client JSON through and packs manual credentials", () => {
  const json = '{"installed":{"client_id":"app"}}';
  assert.equal(driveOAuthClientInput(json, "", ""), json);
  assert.deepEqual(JSON.parse(driveOAuthClientInput("", " app ", " secret ")), {
    client_id: "app",
    client_secret: "secret",
  });
  assert.equal(driveOAuthClientInput("", "app", ""), "");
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

test("an unreadable key file ends the upload while another is still read", async () => {
  const outcome = await uploadDriveKeys(
    [
      { name: "slow.json", size: 2, text: () => new Promise<string>(() => {}) },
      {
        name: "gone.json",
        size: 2,
        text: async () => {
          throw new Error("gone");
        },
      },
    ],
    async () => {
      throw new Error("must not send");
    },
  );
  assert.deepEqual(outcome, { kind: "unreadable", fileName: "gone.json" });
});

test("a key file that cannot be read is told apart from a failed request", async () => {
  const outcome = await uploadDriveKeys(
    [
      {
        name: "gone.json",
        size: 2,
        text: () => Promise.reject(new Error("NotFoundError")),
      },
    ],
    async () => {
      throw new Error("must not send");
    },
  );
  assert.deepEqual(outcome, { kind: "unreadable", fileName: "gone.json" });
});

test("an action settles as failed when it rejects or answers false", async () => {
  const error = new Error("unreadable");
  assert.deepEqual(
    await settleDriveAction(() => Promise.reject(error), "done"),
    { ok: false, error },
  );
  assert.deepEqual(
    await settleDriveAction(async () => ({ data: { done: false } }), "done"),
    { ok: false, error: undefined },
  );
  assert.deepEqual(
    await settleDriveAction(async () => ({ data: { done: true } }), "done"),
    { ok: true, value: true },
  );
});

test("a refused permission drops what was shown; another failure keeps it", () => {
  const shown = driveLoadAnswered<string>(
    { loading: true, data: null, failed: false, error: null, denied: false },
    { data: "emails" },
    false,
  );
  const error = new Error("boom");
  assert.equal(driveLoadAnswered(shown, { error }, false).data, "emails");
  assert.equal(driveLoadAnswered(shown, { error }, false).failed, true);
  const denied = driveLoadAnswered(shown, { error }, true);
  assert.equal(denied.data, null);
  assert.equal(denied.denied, true);
});

test("reloads asked while one runs make exactly one more, awaited by all", async () => {
  const releases: (() => void)[] = [];
  const run = createCoalescedRun(
    () => new Promise<void>((resolve) => releases.push(resolve)),
  );
  let finished = 0;
  const first = run().then(() => (finished += 1));
  const second = run().then(() => (finished += 1));
  const third = run().then(() => (finished += 1));
  assert.equal(releases.length, 1);
  releases[0]();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(releases.length, 2);
  assert.equal(finished, 0);
  releases[1]();
  await Promise.all([first, second, third]);
  assert.equal(releases.length, 2);
});

test("an id repeated inside one page is listed once", () => {
  assert.deepEqual(appendDrivePage([], [{ id: "1" }, { id: "1" }]), [
    { id: "1" },
  ]);
});

test("a retry asks for the page that failed, even after an empty one", () => {
  const first = driveListingAnswered(driveListingAsked(null, null), {
    items: [],
    nextPageToken: "p2",
  });
  const failed = driveListingAnswered(driveListingAsked(first, "p2"), null);
  assert.equal(failed.askedToken, "p2");
  assert.equal(failed.failed, true);
  assert.equal(failed.nextPageToken, "p2");
});

test("the mutation mark is released before a reload that is still pending", async () => {
  const steps: string[] = [];
  let release = () => {};
  const done = runThenReload(
    (running) => steps.push(running ? "mark" : "unmark"),
    async () => {
      steps.push("mutate");
      return true;
    },
    () => {
      steps.push("reload");
      return new Promise<void>((resolve) => (release = resolve));
    },
  );
  await new Promise((resolve) => setImmediate(resolve));
  assert.deepEqual(steps, ["mark", "mutate", "unmark", "reload"]);
  release();
  await done;
});

test("a reload that rejects leaves no mark, and a refused mutation reloads nothing", async () => {
  const marks: boolean[] = [];
  const mark = (running: boolean) => marks.push(running);
  await assert.rejects(
    runThenReload(
      mark,
      async () => true,
      () => Promise.reject(new Error("reload")),
    ),
  );
  assert.deepEqual(marks, [true, false]);
  await runThenReload(
    mark,
    async () => false,
    async () => assert.fail("must not reload"),
  );
  await assert.rejects(
    runThenReload(
      mark,
      () => Promise.reject(new Error("mutation")),
      async () => assert.fail("must not reload"),
    ),
  );
  assert.deepEqual(marks, [true, false, true, false, true, false]);
});

test("a reload asked while one that rejects runs is still made", async () => {
  let runs = 0;
  let reject = (_: Error) => {};
  const run = createCoalescedRun(() => {
    runs += 1;
    return runs === 1
      ? new Promise<void>((_, no) => (reject = no))
      : Promise.resolve();
  });
  const first = run();
  const second = run();
  reject(new Error("first"));
  await Promise.all([first, second]);
  assert.equal(runs, 2);
});
