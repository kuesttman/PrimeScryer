import assert from "node:assert/strict";
import test from "node:test";

import { analyzeCatalogFile, catalogFileError } from "./catalog-file-upload.ts";

const file = new File(["#EXTM3U"], "synthetic.m3u");
const analysis = {
  movies: 4,
  episodes: 3,
  rejected: 1,
  live: 2,
  servers: 64,
  serversCapped: true,
  convertible: false,
  analysisId: null,
  reason: "CATALOG_SOURCE_FILE_NOT_CONVERTIBLE",
};

function upload(token: string | null = "synthetic") {
  const controller = new AbortController();
  const progress: number[] = [];
  const headers: Record<string, string> = {};
  const request = {
    upload: { onprogress: (_event: { loaded: number; total: number }) => {} },
    status: 200,
    withCredentials: false,
    response: {} as unknown,
    open(method: string, url: string) {
      assert.equal(method, "POST");
      assert.equal(url, "/synthetic");
    },
    setRequestHeader(key: string, value: string) {
      headers[key] = value;
    },
    send(body: unknown) {
      assert.equal(body, file);
    },
    abort() {
      this.aborted = true;
      this.onabort();
    },
    aborted: false,
    onabort() {},
    ontimeout() {},
    onerror() {},
    onload() {},
  };
  const result = analyzeCatalogFile({
    request: request as unknown as XMLHttpRequest,
    url: "/synthetic",
    file,
    signal: controller.signal,
    onProgress: (percent) => progress.push(percent),
    token,
    proof: token ? null : "synthetic-proof",
  });
  return { request, result, progress, controller, headers };
}

test("upload posts the file as raw bytes, reports progress and preserves a non-convertible summary", async () => {
  const { request, progress, result, headers } = upload();
  assert.equal(headers.Authorization, "Bearer synthetic");
  request.upload.onprogress({ loaded: 1, total: 4 });
  request.upload.onprogress({ loaded: 4, total: 4 });
  assert.deepEqual(progress, [25, 100]);
  request.response = analysis;
  request.onload();
  assert.deepEqual(await result, { analysis });
});

test("cancellation aborts the upload and a late response cannot restore the ID", async () => {
  const { request, controller, result } = upload();
  controller.abort();
  assert.equal(request.aborted, true);
  request.response = { ...analysis, convertible: true, analysisId: "late" };
  request.onload();
  assert.equal(await result, null);
});

test("failure handling uses only known codes and refuses malformed summaries", async () => {
  const { request, result } = upload();
  request.status = 429;
  request.response = {
    reason: "CATALOG_SOURCE_FILE_ANALYSIS_BUSY",
    message: "untrusted",
  };
  request.onload();
  assert.deepEqual(await result, {
    errorKey: "catalogSources.refusal.fileAnalysisBusy",
  });
  const broken = upload();
  broken.request.response = {
    ...analysis,
    convertible: true,
    movies: "untrusted",
  };
  broken.request.onload();
  assert.deepEqual(await broken.result, {
    errorKey: "catalogSources.uploadError",
  });
});

test("the picker and drop zone share file format and size limits", () => {
  const size = 512 * 1024 * 1024;
  for (const name of ["list.m3u", "list.M3U8", "list.gz"]) {
    assert.equal(catalogFileError({ name, size }), null);
  }
  assert.equal(
    catalogFileError({ name: "list.gz", size: size + 1 }),
    "catalogSources.refusal.fileTooLarge",
  );
  assert.equal(
    catalogFileError({ name: "list.txt", size }),
    "catalogSources.refusal.fileInvalid",
  );
  assert.equal(
    catalogFileError({ name: "list.m3u", size: 0 }),
    "catalogSources.uploadEmpty",
  );
});

test("an authless session sends its web proof and a successful response keeps only summary fields", async () => {
  const { request, headers, result } = upload(null);
  assert.equal(headers["x-scryer-web-client"], "synthetic-proof");
  assert.equal(headers.Authorization, undefined);
  assert.equal(request.withCredentials, true);
  const summary = {
    ...analysis,
    servers: 1,
    serversCapped: false,
    analysisId: "single-use",
    convertible: true,
    reason: null,
  };
  request.response = { ...summary, unexpected: "untrusted" };
  request.onload();
  assert.deepEqual(await result, { analysis: summary });
});

test("an interrupted upload is distinct from malformed playlist content", async () => {
  for (const event of ["ontimeout", "onerror", "onload"] as const) {
    const { request, result } = upload();
    request.status = 408;
    request.response = { reason: "CATALOG_SOURCE_FILE_UPLOAD_INTERRUPTED" };
    request[event]();
    assert.deepEqual(await result, {
      errorKey: "catalogSources.refusal.fileUploadInterrupted",
    });
  }
});

test("staged replacements preserve the ticket and numeric delta only", async () => {
  const { request, result } = upload();
  const staged = {
    ...analysis,
    analysisId: "opaque",
    reason: null,
    added: 3,
    removed: 0,
  };
  request.response = { ...staged, path: "untrusted", url: "untrusted" };
  request.onload();
  assert.deepEqual(await result, { analysis: staged });
});

test("a full pending playlist queue reports the specific refusal without exposing input", async () => {
  const { request, result } = upload();
  request.status = 429;
  request.response = {
    reason: "CATALOG_SOURCE_FILE_PENDING_LIMIT",
    message: "untrusted",
  };
  request.onload();
  assert.deepEqual(await result, {
    errorKey: "catalogSources.refusal.filePendingLimit",
  });
});
