import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, parse, validate, visit } from "graphql";

import {
  operationsActivityQuery,
  operationsCatalogSourcesQuery,
  operationsSystemQuery,
} from "./operations-center.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

/** The root fields a document selects, and every field name it mentions. */
function fieldsOf(source: string): { roots: string[]; all: Set<string> } {
  const document = parse(source);
  const all = new Set<string>();
  visit(document, {
    Field(node) {
      all.add(node.name.value);
    },
  });
  const roots = document.definitions.flatMap((definition) =>
    definition.kind === "OperationDefinition"
      ? definition.selectionSet.selections.flatMap((selection) =>
          selection.kind === "Field" ? [selection.name.value] : [],
        )
      : [],
  );
  return { roots, all };
}

test("every operations document validates against the schema", () => {
  for (const source of [
    operationsActivityQuery,
    operationsSystemQuery,
    operationsCatalogSourcesQuery,
  ]) {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
    );
  }
});

// `latestJobRuns` and `latestCompletedLibraryScanRuns` refuse a caller
// without system settings management, and one refused root field fails the
// whole request. Selected beside `activeJobRuns`, they took away the runs a
// member is allowed to see.
test("the activity read selects only what every signed-in user may read", () => {
  assert.deepEqual(fieldsOf(operationsActivityQuery).roots, [
    "activeJobRuns",
    "failedJobRuns",
  ]);
});

test("the guarded job reads travel in a request of their own", () => {
  assert.deepEqual(fieldsOf(operationsSystemQuery).roots, [
    "services",
    "latestJobRuns",
    "latestCompletedLibraryScanRuns",
  ]);
});

test("the latest runs carry no summary; the counts come from the finished scans", () => {
  const document = parse(operationsSystemQuery);
  const selected = new Map<string, string[]>();
  visit(document, {
    Field(node) {
      if (!node.selectionSet) return;
      selected.set(
        node.name.value,
        node.selectionSet.selections.flatMap((selection) =>
          selection.kind === "Field" ? [selection.name.value] : [],
        ),
      );
    },
  });
  assert.ok(!selected.get("latestJobRuns")?.includes("summaryJson"));
  assert.ok(
    selected.get("latestCompletedLibraryScanRuns")?.includes("summaryJson"),
  );
});

test("the catalog read is one root field for every source and selects no comparison row", () => {
  const { roots, all } = fieldsOf(operationsCatalogSourcesQuery);
  assert.deepEqual(roots, ["catalogSources"]);
  assert.ok(all.has("comparisons"));
  assert.ok(!all.has("catalogComparisonPage"));
  assert.ok(!all.has("candidates"));
});

test("the block does not read the root folders itself", () => {
  for (const source of [
    operationsActivityQuery,
    operationsSystemQuery,
    operationsCatalogSourcesQuery,
  ]) {
    assert.ok(!fieldsOf(source).all.has("storageRoots"));
  }
});
