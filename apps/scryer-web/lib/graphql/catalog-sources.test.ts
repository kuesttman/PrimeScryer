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
  assert.equal(documents.length, 13);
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

test("only the list and the account editor request live transfer data", () => {
  const liveReaders = documents
    .filter(([, source]) => source.includes("transferStatus"))
    .map(([name]) => name)
    .sort();
  assert.deepEqual(liveReaders, [
    "catalogSourceAccountsQuery",
    "catalogSourcesQuery",
  ]);
  assert.doesNotMatch(
    catalogSources.catalogSourcesQuery,
    /cooldownReason|label|kind/,
  );
  for (const [, source] of documents) {
    assert.doesNotMatch(source, /\b(?:url|password|username|server)\b/);
  }
});
