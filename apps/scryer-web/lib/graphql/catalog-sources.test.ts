import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, parse, validate } from "graphql";

import * as catalogSources from "./catalog-sources.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

const documents: Array<[string, string]> = Object.entries(catalogSources);

test("collects every catalog source operation", () => {
  assert.equal(documents.length, 9);
});

test("every catalog source operation validates against the API schema", () => {
  for (const [name, source] of documents) {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
      name,
    );
  }
});
