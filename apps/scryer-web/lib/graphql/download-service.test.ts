import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, parse, validate, isObjectType } from "graphql";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("the download service connection never exposes the access key", () => {
  const connection = schema.getType("DownloadServiceConnection");
  assert.ok(isObjectType(connection));
  assert.deepEqual(Object.keys(connection.getFields()).sort(), [
    "baseUrl",
    "checkedAt",
    "enabled",
    "hasKey",
    "name",
    "resultCode",
  ]);
});

test("all nine download service operations validate against the public API", async () => {
  const documents = await import("./download-service.ts");
  assert.equal(Object.keys(documents).length, 9);
  for (const [name, document] of Object.entries(documents)) {
    assert.deepEqual(
      validate(schema, parse(document)).map((e) => e.message),
      [],
      name,
    );
  }
});
