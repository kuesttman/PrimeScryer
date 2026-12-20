import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, parse, validate } from "graphql";

import * as catalogComparison from "./catalog-comparison.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

const documents: Array<[string, string]> = Object.entries(catalogComparison);

test("collects every catalog comparison operation", () => {
  assert.equal(documents.length, 8);
});

test("every catalog comparison operation validates against the API schema", () => {
  for (const [name, source] of documents) {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
      name,
    );
  }
});
