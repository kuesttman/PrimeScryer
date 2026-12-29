import assert from "node:assert/strict";
import { test } from "node:test";
import {
  EXAMPLE_INTAKE_RULE,
  mergeIntakePage,
  sameIntakeDraft,
} from "./intake-draft.ts";

test("a preview stays current only for the same ordered rules and folder", () => {
  const rules = [
    EXAMPLE_INTAKE_RULE,
    { ...EXAMPLE_INTAKE_RULE, pattern: "**/Other/" },
  ];
  const draft = { rootId: "root", folderId: "sub", rules };
  assert.equal(
    sameIntakeDraft(draft, {
      ...draft,
      rules: rules.map((rule) => ({ ...rule })),
    }),
    true,
  );
  assert.equal(
    sameIntakeDraft(draft, { ...draft, rules: [...rules].reverse() }),
    false,
  );
  assert.equal(
    sameIntakeDraft(draft, { ...draft, folderId: "another" }),
    false,
  );
});

test("the example prunes a directory at any depth", () => {
  assert.deepEqual(EXAMPLE_INTAKE_RULE, {
    action: "EXCLUDE",
    syntax: "GLOB",
    target: "DIRECTORY",
    pattern: "**/Samples/",
  });
});

test("loading more profiles appends new rows and advances the cursor", () => {
  const first = { items: [{ id: "a" }, { id: "b" }], nextCursor: "first" };
  const next = { items: [{ id: "b" }, { id: "c" }], nextCursor: "second" };
  assert.deepEqual(mergeIntakePage(first, next), {
    items: [{ id: "a" }, { id: "b" }, { id: "c" }],
    nextCursor: "second",
  });
});

test("a repeated row within a cursor page appears only once", () => {
  const repeated = { items: [{ id: "a" }, { id: "a" }], nextCursor: "next" };
  assert.deepEqual(mergeIntakePage(null, repeated), {
    items: [{ id: "a" }],
    nextCursor: "next",
  });
});
