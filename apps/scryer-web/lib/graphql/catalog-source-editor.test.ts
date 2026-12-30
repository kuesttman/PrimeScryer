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
  updateCatalogSourceAccountMutation,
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

function analyzedAccount() {
  return {
    ...newAccountDraft("file", "Demo"),
    kind: "M3U_FILE" as const,
    fileAnalysis: {
      movies: 1,
      episodes: 0,
      live: 0,
      rejected: 0,
      servers: 1,
      serversCapped: false,
      convertible: true,
      analysisId: "single-use",
      reason: null,
    },
  };
}

test("an expired file analysis is flagged on its own card and cannot be resubmitted", async () => {
  const source = newSource();
  const file = analyzedAccount();
  const sent: unknown[] = [];
  const client = mockClient((_document, vars) => {
    sent.push(vars.input);
    return failure("CATALOG_SOURCE_FILE_ANALYSIS_INVALID");
  });
  const result = await saveCatalogSourceEditor(client, {
    ...source,
    accounts: [file],
  });
  assert.equal(
    result.editor.accounts[0].errorKey,
    "catalogSources.refusal.fileAnalysisInvalid",
  );
  assert.equal(result.editor.accounts[0].fileAnalysis, undefined);
  await saveCatalogSourceEditor(client, result.editor);
  assert.equal(sent.length, 1);
});

test("a successful file conversion creates and then replaces a normal Xtream account", async () => {
  const source = newSource();
  const account = {
    ...savedAccount("1"),
    label: "Demo",
    kind: "XTREAM" as const,
  };
  const requests: unknown[] = [];
  const client = mockClient((document, vars) => {
    if (document === createCatalogSourceMutation) {
      requests.push((vars.input as { accounts: unknown[] }).accounts[0]);
      return {
        data: {
          createCatalogSource: {
            id: "source",
            name: source.draft.name,
            accounts: [account],
          },
        },
      };
    }
    if (document === updateCatalogSourceAccountMutation) {
      requests.push(vars.input);
      return { data: { updateCatalogSourceAccount: { accounts: [account] } } };
    }
    return {};
  });
  const file = analyzedAccount();
  const created = await saveCatalogSourceEditor(client, {
    ...source,
    accounts: [file],
  });
  const row = created.editor.accounts[0];
  assert.equal(row.saved?.kind, "XTREAM");
  assert.equal(row.fileAnalysis, undefined);
  const replaced = await saveCatalogSourceEditor(client, {
    ...created.editor,
    accounts: [
      {
        ...row,
        kind: "M3U_FILE",
        replacing: true,
        fileAnalysis: { ...file.fileAnalysis, analysisId: "second" },
      },
    ],
  });
  assert.equal(replaced.editor.accounts[0].fileAnalysis, undefined);
  assert.deepEqual(
    requests,
    ["single-use", "second"].map((analysisId) => ({
      label: "Demo",
      kind: "XTREAM",
      enabled: true,
      connections: 1,
      analysisId,
    })),
  );
});

test("a source-level refusal and MFA both preserve the analyses for retry", async () => {
  const source = newSource();
  const first = analyzedAccount();
  const second = {
    ...first,
    key: "file-2",
    fileAnalysis: { ...first.fileAnalysis, analysisId: "other" },
  };
  const editor = { ...source, accounts: [first, second] };
  const refused = await saveCatalogSourceEditor(
    mockClient(() => failure("CATALOG_SOURCE_NAME_TAKEN")),
    editor,
  );
  assert.deepEqual(refused.editor.accounts[0].fileAnalysis, first.fileAnalysis);
  assert.equal(refused.editor.accounts[1].fileAnalysis?.analysisId, "other");
  const challenged = await saveCatalogSourceEditor(
    mockClient(() => ({
      error: new CombinedError({
        graphQLErrors: [
          { message: "Confirm", extensions: { code: "MFA_STEP_UP_REQUIRED" } },
        ],
      }),
    })),
    editor,
  );
  assert.equal(
    challenged.editor.accounts[0].fileAnalysis?.analysisId,
    "single-use",
  );
  assert.equal(challenged.editor.accounts[1].fileAnalysis?.analysisId, "other");
});

test("the account limit preserves the same analysis ID for retry", async () => {
  const file = analyzedAccount();
  const draft = { ...newSource().draft, id: "existing" };
  const submitted: unknown[] = [];
  const client = mockClient((_doc, vars) => {
    submitted.push((vars.input as { analysisId: string }).analysisId);
    return failure("CATALOG_SOURCE_ACCOUNT_LIMIT_REACHED");
  });
  const result = await saveCatalogSourceEditor(client, {
    draft,
    baseline: draft,
    accounts: [file],
  });
  assert.equal(
    result.editor.accounts[0].errorKey,
    "catalogSources.refusal.accountLimitReached",
  );
  assert.deepEqual(result.editor.accounts[0].fileAnalysis, file.fileAnalysis);
  await saveCatalogSourceEditor(client, result.editor);
  assert.deepEqual(submitted, ["single-use", "single-use"]);
});
