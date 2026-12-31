import assert from "node:assert/strict";
import test, { after, before } from "node:test";
import { createServer, type ViteDevServer } from "vite";
import type { DownloadQueueItem } from "../types/download-queue.ts";

import { formatFileSize } from "../../components/views/series-overview/helpers.ts";
import { formatByteCount } from "./byte-size.ts";
import { formatStorageSize, formatTebibytes } from "./dashboard.ts";
import { formatReleaseSize } from "./indexer-search.ts";
import { containerTruncatedDetail } from "./media-error-message.ts";
import { formatMediaFileSize } from "./media-info-format.ts";
import { transcodeJobReasonMessage } from "./transcode-error-message.ts";

// activity-utils uses the web app's @/ aliases.
let server: ViteDevServer;
let activity: typeof import("./activity-utils.ts");
before(async () => {
  server = await createServer({
    server: { middlewareMode: true },
    appType: "custom",
    logLevel: "silent",
  });
  activity = (await server.ssrLoadModule(
    "/lib/utils/activity-utils.ts",
  )) as typeof activity;
});
after(async () => {
  await server.close();
});

for (const [lang, decimal] of [
  ["en", "."],
  ["pt-BR", ","],
  ["de", ","],
  // useLanguage writes the app's three-letter codes to the document.
  ["eng", "."],
  ["por", ","],
  ["deu", ","],
]) {
  test(`byte counts follow the UI language (${lang})`, (t) => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, "document");
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: { documentElement: { lang } },
    });
    t.after(() => {
      if (previous) Object.defineProperty(globalThis, "document", previous);
      else Reflect.deleteProperty(globalThis, "document");
    });

    const bytes = 1.5 * 1024 ** 3;
    const size = `1${decimal}5 GiB`;
    assert.equal(formatByteCount(1536), `1${decimal}5 KiB`);
    assert.equal(formatByteCount(512), "512 B");
    assert.equal(
      formatByteCount(bytes, { maxUnit: "MiB", fractionDigits: 1 }),
      `1536${decimal}0 MiB`,
    );
    assert.equal(activity.formatBytes(String(bytes)), size);
    const transfer = activity.deriveQueueRowPresentation(
      {
        titleName: "Test",
        displayState: "IMPORTING",
        importTransferPhase: "COPYING",
        importTransferBytes: bytes,
        importTransferTotalBytes: 2 * bytes,
      } as DownloadQueueItem,
      (key) => key,
    );
    assert.equal(transfer.remainingLabel, `${size} / 3${decimal}0 GiB`);
    assert.equal(formatFileSize(bytes), size);
    assert.equal(formatReleaseSize(bytes), size);
    assert.equal(formatMediaFileSize(bytes), `1${decimal}50 GiB`);
    assert.deepEqual(formatStorageSize(bytes), {
      value: `1${decimal}5`,
      unit: "GiB",
    });
    assert.equal(formatTebibytes(bytes * 1024), `1${decimal}5`);
    assert.equal(
      containerTruncatedDetail(
        {
          structure: "UNKNOWN",
          declaredEnd: 2 * bytes,
          fileLength: bytes,
          missingBytes: bytes,
        },
        (_, values) => String(values?.missingBytes),
      ),
      size,
    );
    assert.equal(
      transcodeJobReasonMessage(
        "TRANSCODE_JOB_WAITING_FOR_SCRATCH_SPACE",
        [
          { key: "availableBytes", value: String(bytes) },
          { key: "requiredBytes", value: String(bytes * 2) },
        ],
        (_, values) => String(values?.available),
        String,
      ),
      size,
    );
  });
}
