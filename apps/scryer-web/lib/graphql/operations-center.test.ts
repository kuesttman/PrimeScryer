import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, parse, validate } from "graphql";

import { OPS_CATALOG_SOURCES_LIMIT } from "../utils/operations-center.ts";
import {
  operationsCatalogComparisonsQuery,
  operationsStorageQuery,
} from "./operations-center.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("the comparison document validates for every number of sources it is built for", () => {
  for (let count = 1; count <= OPS_CATALOG_SOURCES_LIMIT; count += 1) {
    const document = parse(operationsCatalogComparisonsQuery(count));
    assert.deepEqual(
      validate(schema, document).map((error) => error.message),
      [],
      `${count} sources`,
    );
  }
});

test("the comparison document selects no rows", () => {
  assert.doesNotMatch(operationsCatalogComparisonsQuery(3), /\bitems\b/);
});

test("the storage read leaves out the catalog sizes", () => {
  assert.doesNotMatch(operationsStorageQuery, /libraryBytes|rootBytes/);
});
