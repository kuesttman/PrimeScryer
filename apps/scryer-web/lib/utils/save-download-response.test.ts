import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";

import {
  filenameFromContentDisposition,
  saveDownloadFromRequest,
} from "./save-download-response.ts";

const FALLBACK = "scryer-release.nzb";

test("the attachment filename comes from the header, preferring filename*", () => {
  assert.equal(
    filenameFromContentDisposition(
      `attachment; filename="Paperman.2012.1080p.WEB-DL.nzb"`,
      FALLBACK,
    ),
    "Paperman.2012.1080p.WEB-DL.nzb",
  );

  // The ASCII fallback is lossy; the encoded form carries the real name.
  assert.equal(
    filenameFromContentDisposition(
      `attachment; filename="__.nzb"; filename*=UTF-8''%E6%9D%B1%E4%BA%AC%2Enzb`,
      FALLBACK,
    ),
    "東京.nzb",
  );

  assert.equal(
    filenameFromContentDisposition(
      String.raw`attachment; filename="Say \"Hi\".nzb"`,
      FALLBACK,
    ),
    `Say "Hi".nzb`,
  );

  assert.equal(
    filenameFromContentDisposition(
      "attachment; filename=bundle.tar.gz",
      FALLBACK,
    ),
    "bundle.tar.gz",
  );
});

test("a missing or unusable disposition header falls back", () => {
  assert.equal(filenameFromContentDisposition(null, FALLBACK), FALLBACK);
  assert.equal(
    filenameFromContentDisposition("attachment", FALLBACK),
    FALLBACK,
  );
  assert.equal(
    filenameFromContentDisposition(`attachment; filename=""`, FALLBACK),
    FALLBACK,
  );
  // A truncated percent escape must not throw the whole download away.
  assert.equal(
    filenameFromContentDisposition(
      `attachment; filename="ok.nzb"; filename*=UTF-8''%E6%9D`,
      FALLBACK,
    ),
    "ok.nzb",
  );
});

function mockGlobal(
  t: TestContext,
  name: "window" | "document",
  value: object,
) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, name);
  Object.defineProperty(globalThis, name, { configurable: true, value });
  t.after(() => {
    if (previous) Object.defineProperty(globalThis, name, previous);
    else Reflect.deleteProperty(globalThis, name);
  });
}

test("opens the picker before requesting or writing the export", async (t) => {
  const events: string[] = [];
  mockGlobal(t, "window", {
    async showSaveFilePicker({ suggestedName }: { suggestedName: string }) {
      events.push("picker");
      assert.equal(suggestedName, "missing.csv");
      return {
        async createWritable() {
          events.push("open");
          return new WritableStream({
            write() {
              events.push("write");
            },
          });
        },
      };
    },
  });
  await saveDownloadFromRequest("missing.csv", async () => {
    events.push("fetch");
    return new Response("inventory");
  });
  assert.deepEqual(events, ["picker", "fetch", "open", "write"]);
});

test("dismissing the picker skips the export request", async (t) => {
  mockGlobal(t, "window", {
    async showSaveFilePicker() {
      throw new DOMException("Dismissed", "AbortError");
    },
  });
  await saveDownloadFromRequest("missing.csv", async () => {
    assert.fail("requested an export after the picker was dismissed");
  });
});

test("an interrupted download aborts the file write", async (t) => {
  const failure = new Error("Interrupted response");
  let aborted: unknown;
  mockGlobal(t, "window", {
    showSaveFilePicker: async () => ({
      createWritable: async () =>
        new WritableStream({
          abort(reason: unknown) {
            aborted = reason;
          },
          close() {
            assert.fail("committed a partial download");
          },
        }),
    }),
  });
  await assert.rejects(
    saveDownloadFromRequest("missing.csv", async () => {
      return new Response(
        new ReadableStream({
          start(controller) {
            controller.error(failure);
          },
        }),
      );
    }),
    failure,
  );
  assert.equal(aborted, failure);
});

test("a refused request does not open a writable file", async (t) => {
  mockGlobal(t, "window", {
    showSaveFilePicker: async () => ({
      createWritable: async () => assert.fail("opened a writable file"),
    }),
  });
  await saveDownloadFromRequest("missing.csv", async () => undefined);
});

test("a browser without the picker downloads the response using an anchor", async (t) => {
  let downloaded: string | undefined;
  let blob: Blob | undefined;
  const anchor = {
    download: "",
    click() {
      downloaded = this.download;
    },
    remove() {},
  };
  mockGlobal(t, "window", {
    URL: {
      createObjectURL(data: Blob) {
        blob = data;
        return "blob:fixture";
      },
      revokeObjectURL() {},
    },
    setTimeout: (callback: () => void) => callback(),
  });
  mockGlobal(t, "document", {
    createElement: () => anchor,
    body: { append() {} },
  });
  await saveDownloadFromRequest("fallback.csv", async () => {
    return new Response("inventory", {
      headers: { "Content-Disposition": 'attachment; filename="missing.csv"' },
    });
  });
  assert.equal(downloaded, "missing.csv");
  assert.equal(await blob?.text(), "inventory");
});
