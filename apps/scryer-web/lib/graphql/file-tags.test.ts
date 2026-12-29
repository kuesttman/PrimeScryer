import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, parse, validate } from "graphql";
import * as queries from "./file-tags.ts";
import { resolveAppRoute } from "../utils/routing.ts";

test("file tags opens directly and preserves filters on canonical redirects", () => {
  const route = resolveAppRoute(
    "/file-tags",
    "?tag=one&library=two&facet=series",
  );
  assert.equal(route.kind, "canonical");
  assert.equal(route.kind === "canonical" && route.route.view, "file-tags");
  assert.deepEqual(
    resolveAppRoute("/file-tags/", "?tag=one&library=two&facet=series"),
    { kind: "redirect", to: "/file-tags?tag=one&library=two&facet=series" },
  );
  assert.equal(resolveAppRoute("/file-tags/unknown").kind, "not-found");
});

test("the tagged file page has a described GraphQL contract", () => {
  const schema = buildSchema(
    readFileSync(
      new URL("../../../../api/graphql/schema.graphql", import.meta.url),
      "utf8",
    ),
  );
  const query = schema.getQueryType()?.getFields().taggedMediaFiles;
  assert.ok(query?.description);
  assert.deepEqual(
    query.args.map((arg) => arg.name),
    ["filter", "first", "after"],
  );
  assert.ok(query.args.every((arg) => arg.description));
  const filter = schema.getType("TaggedMediaFileFilterInput");
  assert.ok(filter && "getFields" in filter);
  assert.deepEqual(Object.keys(filter.getFields()), [
    "tagId",
    "libraryId",
    "facets",
  ]);
  assert.equal(String(filter.getFields().facets.type), "[MediaFacetValue!]");
  const node = schema.getType("TaggedMediaFilePayload");
  assert.ok(node && "getFields" in node);
  assert.equal(
    String(node.getFields().tags.type),
    "[FileTagAssignmentPayload!]!",
  );
  for (const querySource of Object.values(queries)) {
    assert.deepEqual(validate(schema, parse(querySource)), []);
  }
  for (const type of Object.values(schema.getTypeMap())) {
    if (!type.name.startsWith("TaggedMediaFile") || !("getFields" in type))
      continue;
    assert.ok(type.description, type.name);
    for (const field of Object.values(type.getFields())) {
      assert.ok(field.description, `${type.name}.${field.name}`);
    }
  }
});
