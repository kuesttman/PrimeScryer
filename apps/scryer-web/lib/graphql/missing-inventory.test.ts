import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, parse, validate } from "graphql";
import * as queries from "./missing-inventory.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

for (const [name, query] of Object.entries(queries)) {
  test(`${name} is a read-only operation supported by the schema`, () => {
    const document = parse(query);
    assert.ok(
      document.definitions.every(
        (definition) =>
          definition.kind === "OperationDefinition" &&
          definition.operation === "query",
      ),
    );
    assert.deepEqual(validate(schema, document), []);
  });
}
