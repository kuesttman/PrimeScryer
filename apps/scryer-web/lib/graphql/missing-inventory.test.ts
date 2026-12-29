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
  test(`${name} is supported by the schema`, () => {
    const document = parse(query);
    assert.ok(
      document.definitions.every(
        (definition) =>
          definition.kind === "OperationDefinition" &&
          definition.operation === (name.endsWith("Mutation") ? "mutation" : "query"),
      ),
    );
    assert.deepEqual(validate(schema, document), []);
  });
}

test("improvement pagination can omit the total field", () => {
  const document = parse(queries.missingLibraryImprovementsQuery);
  const operation = document.definitions[0];
  assert.equal(operation.kind, "OperationDefinition");
  const page = operation.selectionSet.selections[0];
  assert.equal(page.kind, "Field");
  const total = page.selectionSet?.selections.find(
    (field) => field.kind === "Field" && field.name.value === "total",
  );
  assert.equal(total?.kind, "Field");
  const include = total.directives?.find((directive) => directive.name.value === "include");
  const condition = include?.arguments?.[0]?.value;
  assert.equal(condition?.kind, "Variable");
  assert.equal(condition.name.value, "includeTotal");
});
