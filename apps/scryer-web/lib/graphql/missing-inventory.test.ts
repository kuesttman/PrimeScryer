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
          definition.operation ===
            (name.endsWith("Mutation") ? "mutation" : "query"),
      ),
    );
    assert.deepEqual(validate(schema, document), []);
  });
}

test("improvements list title counts and load totals and episodes separately", () => {
  const operations = [
    queries.missingLibraryImprovementsQuery,
    Reflect.get(queries, "missingLibraryImprovementTotalQuery"),
    Reflect.get(queries, "missingLibraryImprovementEpisodesQuery"),
  ];
  assert.deepEqual(
    operations.map((query) => typeof query),
    ["string", "string", "string"],
  );
  const [page, total, episodes] = operations;
  assert.match(page, /reasons\s*\{\s*reason\s+count\s*\}/);
  assert.doesNotMatch(page, /episodeNumber|\btotal\b/);
  assert.match(total, /\{\s*count\s+truncated\s*\}/);
  assert.match(episodes, /titleId:\s*\$titleId/);
  assert.match(episodes, /episodeNumber/);
});
