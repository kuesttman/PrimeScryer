import assert from "node:assert/strict";
import test from "node:test";

import {
  buildSourceCreate,
  buildSourcePatch,
  moveSourceOrder,
  sourcePageWindow,
  sourceStateTag,
  type SourceDraft,
} from "./acquisition-sources.ts";
import {
  acquisitionSourceRefusalKey,
  isSourceRevisionConflict,
} from "./acquisition-source-error-message.ts";

const draft: SourceDraft = {
  kind: "TORZNAB",
  name: " Example ",
  baseUrl: "",
  apiKey: "",
  downloadClientId: "client",
  requestLimit: "30",
  windowSeconds: "60",
  maxInFlight: "",
};

test("moves the affected positions only and preserves their observed revisions", () => {
  const a = { id: "a", revision: 8 };
  const b = { id: "b", revision: 2 };
  const c = { id: "c", revision: 4 };
  const d = { id: "d", revision: 5 };
  const sources = [a, b, c, d];
  assert.deepEqual(moveSourceOrder(sources, "a", "c"), [b, c, a]);
  assert.deepEqual(moveSourceOrder(sources, "d", "b"), [d, b, c]);
  assert.deepEqual(moveSourceOrder(sources, "b", "a"), [b, a]);
  assert.equal(moveSourceOrder(sources, "a", "a"), null);
  assert.equal(moveSourceOrder(sources, "a", "missing"), null);
  assert.deepEqual(sources, [a, b, c, d]);
});

test("requests the neighboring rows and moves across either edge of a page", () => {
  const sources = Array.from({ length: 103 }, (_, index) => ({
    id: String(index + 1),
    revision: index + 10,
  }));
  const firstPage = sourcePageWindow(0, 50);
  assert.deepEqual(firstPage, {
    offset: 0,
    skip: 0,
    queryOffset: 0,
    first: 51,
  });
  const nextPage = sourcePageWindow(1, 50);
  assert.deepEqual(nextPage, {
    offset: 50,
    skip: 1,
    queryOffset: 49,
    first: 52,
  });

  const { queryOffset, first, skip } = nextPage;
  const rows = sources.slice(queryOffset, queryOffset + first);
  assert.deepEqual(moveSourceOrder(rows, rows[skip].id, rows[skip - 1].id), [
    sources[50],
    sources[49],
  ]);
  assert.deepEqual(
    moveSourceOrder(rows, rows[skip + 49].id, rows[skip + 50].id),
    [sources[100], sources[99]],
  );
});

test("patches only changed fields and replaces the limits together", () => {
  assert.deepEqual(buildSourcePatch(draft, draft), { input: {} });
  assert.deepEqual(buildSourcePatch(draft, { ...draft, name: "Renamed" }), {
    input: { name: "Renamed" },
  });
  assert.deepEqual(buildSourcePatch(draft, { ...draft, maxInFlight: "2" }), {
    input: { limits: { requestLimit: 30, windowSeconds: 60, maxInFlight: 2 } },
  });
  assert.deepEqual(
    buildSourcePatch(draft, { ...draft, requestLimit: "", windowSeconds: "" }),
    { input: { limits: {} } },
  );
});

test("keeps the key absent from a URL-only patch so the server applies its origin rules", () => {
  for (const baseUrl of [
    "https://indexer.example.invalid/api",
    "https://other.example.invalid/api",
  ]) {
    assert.deepEqual(buildSourcePatch(draft, { ...draft, baseUrl }), {
      input: { baseUrl },
    });
  }
});

test("sends a newly supplied key with or without a replacement endpoint", () => {
  const baseUrl = "https://indexer.example.invalid/api";
  assert.deepEqual(
    buildSourcePatch(draft, { ...draft, baseUrl, apiKey: " synthetic-key " }),
    { input: { baseUrl, apiKey: "synthetic-key" } },
  );
  assert.deepEqual(
    buildSourcePatch(draft, { ...draft, apiKey: "synthetic-key" }),
    {
      input: { apiKey: "synthetic-key" },
    },
  );
});

test("clears a stored key only when explicitly requested", () => {
  assert.deepEqual(buildSourcePatch(draft, { ...draft, clearApiKey: true }), {
    input: { apiKey: "" },
  });
  assert.deepEqual(
    buildSourcePatch(draft, {
      ...draft,
      clearApiKey: true,
      baseUrl: "https://indexer.example.invalid/api",
    }),
    { input: { baseUrl: "https://indexer.example.invalid/api", apiKey: "" } },
  );
});

test("creates with only supplied optional settings and checks paired positive Int limits", () => {
  const baseUrl = "https://indexer.example.invalid/api";
  assert.deepEqual(buildSourceCreate({ ...draft, baseUrl }), {
    input: {
      kind: "TORZNAB",
      name: "Example",
      baseUrl,
      downloadClientId: "client",
      limits: { requestLimit: 30, windowSeconds: 60 },
    },
  });
  for (const patch of [
    { windowSeconds: "" },
    { requestLimit: "0" },
    { maxInFlight: "1.2" },
    { maxInFlight: "2147483648" },
  ]) {
    assert.deepEqual(buildSourcePatch(draft, { ...draft, ...patch }), {
      errorKey: "error.reason.ACQUISITION_SOURCE_INVALID_LIMITS",
    });
  }
});

test("enabled and disabled have different text, tone and symbol", () => {
  assert.deepEqual(sourceStateTag(true), {
    key: "label.enabled",
    tone: "positive",
    symbol: "bolt",
  });
  assert.deepEqual(sourceStateTag(false), {
    key: "label.disabled",
    tone: "neutral",
    symbol: "dash",
  });
});

test("identifies revision conflicts from the typed refusal only", () => {
  const error = (code: string, reason?: string) => ({
    graphQLErrors: [
      { message: "Source settings changed.", extensions: { code, reason } },
    ],
  });
  const stale = error("VALIDATION_ERROR", "ACQUISITION_SOURCE_STALE");
  assert.equal(isSourceRevisionConflict(stale), true);
  assert.equal(isSourceRevisionConflict(error("VALIDATION_ERROR")), false);
  assert.equal(
    isSourceRevisionConflict(
      error("INTERNAL_ERROR", "ACQUISITION_SOURCE_STALE"),
    ),
    false,
  );
  assert.equal(
    acquisitionSourceRefusalKey(stale),
    "error.reason.ACQUISITION_SOURCE_STALE",
  );
  assert.equal(
    acquisitionSourceRefusalKey(
      error("NOT_FOUND", "ACQUISITION_SOURCE_NOT_FOUND"),
    ),
    "error.reason.ACQUISITION_SOURCE_NOT_FOUND",
  );
});
