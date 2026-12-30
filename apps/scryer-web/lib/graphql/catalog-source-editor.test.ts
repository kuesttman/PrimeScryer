import assert from "node:assert/strict";
import test from "node:test";
import { CombinedError, type Client } from "urql";

import {
  newAccountDraft,
  type CatalogAccount,
} from "../utils/catalog-source-accounts.ts";
import { emptyCatalogSourceDraft } from "../utils/catalog-sources.ts";
import { saveCatalogSourceEditor } from "./catalog-source-editor.ts";
import {
  addCatalogSourceAccountMutation,
  createCatalogSourceMutation,
} from "./catalog-sources.ts";

function newSource() {
  const baseline = emptyCatalogSourceDraft();
  return {
    baseline,
    draft: { ...baseline, name: "Synthetic source" },
    accounts: ["1", "2", "3"].map((id) => ({
      ...newAccountDraft(id, `Demo ${id}`),
      url: `https://playlist.example.invalid/${id}.m3u`,
    })),
  };
}

function savedAccount(id: string): CatalogAccount {
  return {
    id: `saved-${id}`,
    label: `Demo ${id}`,
    kind: "M3U_URL",
    hasUrl: true,
    enabled: true,
    connections: 1,
    expiresAt: null,
  };
}

function failure(reason: string) {
  return {
    error: new CombinedError({
      graphQLErrors: [
        {
          message: "Details about the submitted address",
          extensions: { code: "VALIDATION_ERROR", reason },
        },
      ],
    }),
  };
}

function mockClient(
  execute: (document: string, variables: Record<string, unknown>) => unknown,
) {
  const mutation = (document: string, variables: Record<string, unknown>) => ({
    toPromise: async () => execute(document, variables),
  });
  return { mutation } as Pick<Client, "mutation">;
}

test("creation starts with the first account the server accepts and retry only adds failed rows", async () => {
  const operations: string[] = [];
  const source = newSource();
  const client = mockClient((document, variables) => {
    operations.push(document);
    if (document === createCatalogSourceMutation) {
      const { accounts } = variables.input as { accounts: { label: string }[] };
      if (accounts[0].label === "Demo 1")
        return failure("CATALOG_SOURCE_URL_INVALID");
      assert.equal(accounts[0].label, "Demo 2");
      return {
        data: {
          createCatalogSource: {
            id: "source",
            name: source.draft.name,
            accounts: [savedAccount("2")],
          },
        },
      };
    }
    assert.equal(document, addCatalogSourceAccountMutation);
    assert.equal(variables.sourceId, "source");
    return failure("CATALOG_SOURCE_URL_SCHEME_UNSUPPORTED");
  });

  const first = await saveCatalogSourceEditor(client, source);
  assert.deepEqual(operations, [
    createCatalogSourceMutation,
    createCatalogSourceMutation,
    addCatalogSourceAccountMutation,
  ]);
  assert.equal(first.editor.draft.id, "source");
  assert.deepEqual(
    first.editor.accounts.map((row) => row.saved?.id ?? row.errorKey),
    [
      "catalogSources.refusal.urlInvalid",
      "saved-2",
      "catalogSources.refusal.urlSchemeUnsupported",
    ],
  );
  assert.equal(first.editor.accounts[2].url, source.accounts[2].url);
  assert.equal(first.editor.accounts[1].url, "");

  operations.length = 0;
  await saveCatalogSourceEditor(client, first.editor);
  assert.deepEqual(operations, [
    addCatalogSourceAccountMutation,
    addCatalogSourceAccountMutation,
  ]);
});

test("a lost add response keeps the uncertain row, continues the batch and is never replayed", async () => {
  const source = newSource();
  const draft = { ...source.draft, id: "source" };
  const calls: string[] = [];
  const client = mockClient((document, variables) => {
    assert.equal(document, addCatalogSourceAccountMutation);
    const { label } = variables.input as { label: string };
    calls.push(label);
    if (label === "Demo 1") {
      throw new Error("synthetic lost response");
    }
    return {
      data: {
        addCatalogSourceAccount: {
          accounts: [
            savedAccount("1"),
            savedAccount("2"),
            ...(label === "Demo 3" ? [savedAccount("3")] : []),
          ],
        },
      },
    };
  });
  const first = await saveCatalogSourceEditor(client, {
    draft,
    baseline: draft,
    accounts: source.accounts,
  });
  assert.deepEqual(calls, ["Demo 1", "Demo 2", "Demo 3"]);
  assert.equal(first.editor.accounts[0].uncertain, true);
  assert.equal(
    first.editor.accounts[0].errorKey,
    "catalogSources.accounts.unconfirmed",
  );
  assert.equal(first.editor.accounts[1].saved?.id, "saved-2");
  assert.equal(first.editor.accounts[2].saved?.id, "saved-3");

  calls.length = 0;
  await saveCatalogSourceEditor(client, first.editor);
  assert.deepEqual(calls, []);
});

test("upload creation omits account input even if the previous URL draft had an error", async () => {
  const editor = newSource();
  editor.draft.origin = "UPLOAD";
  const client = mockClient((document, variables) => {
    assert.equal(document, createCatalogSourceMutation);
    assert.equal(variables.withAccount, false);
    assert.ok(!Object.hasOwn(variables.input as object, "accounts"));
    return {
      data: {
        createCatalogSource: { id: "new-upload", name: editor.draft.name },
      },
    };
  });
  const result = await saveCatalogSourceEditor(client, {
    ...editor,
    accounts: [
      { ...editor.accounts[0], errorKey: "catalogSources.refusal.urlInvalid" },
    ],
  });
  assert.equal(result.editor.draft.id, "new-upload");
  assert.deepEqual(result.editor.accounts, []);
});

test("a refused authentication check lets the same account be saved after confirmation", async () => {
  const source = newSource();
  const draft = { ...source.draft, id: "source" };
  const editor = { draft, baseline: draft, accounts: [source.accounts[0]] };
  const refused = await saveCatalogSourceEditor(
    mockClient(() => ({
      error: new CombinedError({
        graphQLErrors: [
          {
            message: "Authentication confirmation required",
            extensions: { code: "MFA_STEP_UP_REQUIRED" },
          },
        ],
      }),
    })),
    editor,
  );
  assert.equal(refused.editor.accounts[0].errorKey, "error.mfaStepUpRequired");
  assert.equal(refused.editor.accounts[0].uncertain, undefined);

  const retried = await saveCatalogSourceEditor(
    mockClient(() => ({
      data: { addCatalogSourceAccount: { accounts: [savedAccount("1")] } },
    })),
    refused.editor,
  );
  assert.equal(retried.editor.accounts[0].saved?.id, "saved-1");
});

test("a coded refusal can be sent again; an internal error stays unconfirmed", async () => {
  const source = newSource();
  const draft = { ...source.draft, id: "source" };
  const editor = { draft, baseline: draft, accounts: [source.accounts[0]] };
  for (const [code, uncertain] of [
    ["TEMPORARY_UNAVAILABLE", undefined],
    ["RATE_LIMITED", undefined],
    ["INTERNAL_ERROR", true],
  ] as const) {
    const refused = await saveCatalogSourceEditor(
      mockClient(() => ({
        error: new CombinedError({
          graphQLErrors: [{ message: "Refused", extensions: { code } }],
        }),
      })),
      editor,
    );
    assert.equal(refused.editor.accounts[0].uncertain, uncertain, code);
    assert.equal(
      refused.editor.accounts[0].errorKey,
      uncertain
        ? "catalogSources.accounts.unconfirmed"
        : "catalogSources.accounts.saveError",
      code,
    );
  }
});
