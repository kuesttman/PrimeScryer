import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, isObjectType, parse, validate } from "graphql";

import * as documents from "./index-sources.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("an index site says whether it has a password and never returns it", () => {
  const site = schema.getType("IndexSource");
  assert.ok(isObjectType(site));
  assert.deepEqual(Object.keys(site.getFields()).sort(), [
    "baseUrl",
    "checkedAt",
    "hasPassword",
    "id",
    "itemCount",
    "name",
    "resultCode",
  ]);
});

test("the index site operations validate against the public API", () => {
  const entries = Object.entries(documents);
  assert.equal(entries.length, 5);
  for (const [name, document] of entries) {
    const errors = validate(schema, parse(document));
    assert.deepEqual(
      errors.map(({ message }) => message),
      [],
      name,
    );
  }
});
