import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import en from "../i18n/locales/en.ts";
import type { IndexSource } from "../graphql/index-sources.ts";
import {
  INDEX_SOURCE_REFUSAL_KEYS,
  INDEX_SOURCE_RESULT_TAGS,
  indexSourceErrorMessage,
  indexSourceInput,
  indexSourceResultTag,
  withIndexSource,
} from "./index-sources.ts";

test("every server code is translated exactly once", () => {
  const source = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/index_source/refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  const codes = [...source.matchAll(/= "(INDEX_SOURCE_[A-Z_]+)";/g)].map(
    (match) => match[1],
  );
  const keys = {
    ...INDEX_SOURCE_REFUSAL_KEYS,
    ...Object.fromEntries(
      Object.entries(INDEX_SOURCE_RESULT_TAGS).map(([code, { key }]) => [
        code,
        key,
      ]),
    ),
  };
  assert.deepEqual(Object.keys(keys).sort(), codes.sort());
  for (const key of Object.values(keys)) assert.ok(en[key], key);
  assert.equal(indexSourceResultTag("constructor"), null);
});

test("a refusal is explained by its code, not by its sentence", () => {
  const error = (reason: string) => ({
    graphQLErrors: [
      {
        message: "server sentence",
        extensions: { code: "VALIDATION_ERROR", reason },
      },
    ],
  });
  const t = (key: string) => en[key] ?? key;
  assert.equal(
    indexSourceErrorMessage(error("INDEX_SOURCE_LIMIT"), t),
    en["indexSources.refusal.limit"],
  );
  assert.equal(
    indexSourceErrorMessage(error("INDEX_SOURCE_LATER"), t),
    "server sentence",
  );
});

test("an empty password is kept and removal wins over a typed one", () => {
  const draft = {
    name: " Fixture ",
    baseUrl: " https://index.example/ ",
    password: "",
    removePassword: false,
  };
  const plain = { name: "Fixture", baseUrl: "https://index.example/" };
  assert.deepEqual(indexSourceInput(draft), plain);
  // Spaces may be part of a password.
  assert.deepEqual(indexSourceInput({ ...draft, password: " a " }), {
    ...plain,
    password: " a ",
  });
  assert.deepEqual(
    indexSourceInput({ ...draft, password: "a", removePassword: true }),
    { ...plain, removePassword: true },
  );
});

test("a saved site replaces its row or joins the end", () => {
  const site = (id: string, name: string) => ({ id, name }) as IndexSource;
  const list = [site("1", "A"), site("2", "B")];
  const names = (sources: IndexSource[]) => sources.map(({ name }) => name);
  assert.deepEqual(names(withIndexSource(list, site("1", "C"))), ["C", "B"]);
  assert.deepEqual(names(withIndexSource(list, site("3", "C"))), [
    "A",
    "B",
    "C",
  ]);
});
