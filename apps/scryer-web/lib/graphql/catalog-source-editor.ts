import type { Client, CombinedError } from "urql";

import {
  type AccountWriteResult,
  type CatalogAccount,
  type CatalogAccountDraft,
  type CatalogAccountInput,
  saveAccountChanges,
} from "../utils/catalog-source-accounts.ts";
import { catalogSourceRefusalKey } from "../utils/catalog-source-error-message.ts";
import {
  type CatalogSourceDraft,
  catalogSourceInputFromDraft,
} from "../utils/catalog-sources.ts";

import {
  addCatalogSourceAccountMutation,
  createCatalogSourceMutation,
  removeCatalogSourceAccountMutation,
  updateCatalogSourceAccountMutation,
  updateCatalogSourceMutation,
} from "./catalog-sources.ts";
import { isMfaStepUpRequiredError } from "./error-message.ts";

export type CatalogSourceEditor = {
  draft: CatalogSourceDraft;
  baseline: CatalogSourceDraft;
  accounts: CatalogAccountDraft[];
};

export function sourceSettingsChanged({
  draft,
  baseline,
}: CatalogSourceEditor): boolean {
  return (
    draft.name !== baseline.name ||
    draft.origin !== baseline.origin ||
    draft.intervalHours !== baseline.intervalHours ||
    draft.enabled !== baseline.enabled
  );
}

const SAVE_ERROR = "catalogSources.saveError";
const ACCOUNT_SAVE_ERROR = "catalogSources.accounts.saveError";
const UNCONFIRMED = "catalogSources.accounts.unconfirmed";

// With no source ID, a refused first account can be skipped. A refusal of
// the source itself stops creation so the provider settings can be corrected.
const FIRST_ACCOUNT_ERRORS = new Set([
  "catalogSources.refusal.accountConnectionsInvalid",
  "catalogSources.refusal.accountInputInvalid",
  "catalogSources.refusal.fileAnalysisInvalid",
  "catalogSources.refusal.urlRequired",
  "catalogSources.refusal.urlInvalid",
  "catalogSources.refusal.urlSchemeUnsupported",
  "catalogSources.refusal.urlEmbeddedCredentials",
]);

// The access check runs before the write, so nothing was saved and the same
// change can be sent again after the confirmation.
function refusalKey(error: unknown): string | null {
  return (
    catalogSourceRefusalKey(error) ??
    (isMfaStepUpRequiredError(error) ? "error.mfaStepUpRequired" : null)
  );
}

// A coded refusal is the server's own answer: nothing was written. Only an
// internal error leaves that open, because it can follow the write.
function refusedByServer(error: CombinedError | undefined): boolean {
  return Boolean(
    error &&
    !error.networkError &&
    error.graphQLErrors.length > 0 &&
    error.graphQLErrors.every(
      ({ extensions }) =>
        typeof extensions?.code === "string" &&
        extensions.code !== "INTERNAL_ERROR",
    ),
  );
}

type WithAccounts = { accounts: CatalogAccount[] };
type SavedSource = { id: string; name: string };

export async function saveCatalogSourceEditor(
  client: Pick<Client, "mutation">,
  editor: CatalogSourceEditor,
) {
  const { draft, baseline, accounts } = editor;
  const built = catalogSourceInputFromDraft(draft);
  let next = editor;
  let changed = false;
  let errorKey: string | null = null;
  let sourceUnconfirmed = false;

  if (built.kind === "invalid") {
    return { editor, changed, errorKey: built.errorKey, sourceUnconfirmed };
  }

  const saveSource = (saved: SavedSource) => {
    const savedDraft = { ...draft, id: saved.id, name: saved.name };
    next = { ...next, draft: savedDraft, baseline: savedDraft };
    changed = true;
  };
  const knownIds = new Set(
    accounts.flatMap((row) => (row.saved ? [row.saved.id] : [])),
  );

  const create = async (first?: CatalogAccountInput) => {
    if (built.kind !== "create") return null;
    const result = await client
      .mutation<{ createCatalogSource: (SavedSource & WithAccounts) | null }>(
        createCatalogSourceMutation,
        {
          input: { ...built.input, ...(first ? { accounts: [first] } : {}) },
          withAccount: Boolean(first),
        },
      )
      .toPromise()
      .catch(() => null);
    const saved = result?.data?.createCatalogSource;
    if (saved) {
      saveSource(saved);
      return saved;
    }
    const refusal = refusalKey(result?.error);
    if (first && refusal && FIRST_ACCOUNT_ERRORS.has(refusal)) return refusal;
    sourceUnconfirmed =
      !refusal && (result?.error?.networkError != null || !result?.error);
    errorKey = refusal ?? (sourceUnconfirmed ? UNCONFIRMED : SAVE_ERROR);
    return null;
  };

  if (
    built.kind === "update" &&
    sourceSettingsChanged({ draft, baseline, accounts })
  ) {
    const result = await client
      .mutation<{ updateCatalogSource: SavedSource | null }>(
        updateCatalogSourceMutation,
        { input: built.input },
      )
      .toPromise()
      .catch(() => null);
    const saved = result?.data?.updateCatalogSource;
    if (!saved) {
      return {
        editor,
        changed,
        errorKey: refusalKey(result?.error) ?? SAVE_ERROR,
        sourceUnconfirmed,
      };
    }
    saveSource(saved);
  } else if (built.kind === "create" && draft.origin === "UPLOAD") {
    if (await create()) next = { ...next, accounts: [] };
  }

  if (draft.origin === "URL") {
    const saved = await saveAccountChanges(
      accounts,
      async (row, change): Promise<AccountWriteResult> => {
        const sourceId = next.draft.id;
        if (sourceId === null) {
          if (change.kind !== "add") return { kind: "stop" };
          const created = await create(change.input);
          if (!created) return { kind: "stop", errorKey };
          if (typeof created === "string")
            return { kind: "failed", errorKey: created };
          const [account] = created.accounts;
          for (const item of created.accounts) knownIds.add(item.id);
          return account && created.accounts.length === 1
            ? { kind: "saved", account }
            : { kind: "failed", errorKey: UNCONFIRMED, uncertain: true };
        }
        if (change.kind === "remove") {
          const result = await client
            .mutation<{ removeCatalogSourceAccount: { id: string } | null }>(
              removeCatalogSourceAccountMutation,
              { sourceId, accountId: change.accountId },
            )
            .toPromise()
            .catch(() => null);
          const refusal = refusalKey(result?.error);
          if (
            result?.data?.removeCatalogSourceAccount ||
            refusal === "catalogSources.refusal.accountNotFound"
          ) {
            knownIds.delete(change.accountId);
            return { kind: "removed" };
          }
          return { kind: "failed", errorKey: refusal ?? ACCOUNT_SAVE_ERROR };
        }
        if (change.kind === "update") {
          const result = await client
            .mutation<{ updateCatalogSourceAccount: WithAccounts | null }>(
              updateCatalogSourceAccountMutation,
              { sourceId, input: change.input, accountId: change.accountId },
            )
            .toPromise()
            .catch(() => null);
          const account =
            result?.data?.updateCatalogSourceAccount?.accounts.find(
              (item) => item.id === change.accountId,
            );
          return account
            ? {
                kind: "saved",
                account: {
                  ...account,
                  transferStatus: row.saved?.transferStatus,
                },
              }
            : {
                kind: "failed",
                errorKey: refusalKey(result?.error) ?? ACCOUNT_SAVE_ERROR,
              };
        }
        const result = await client
          .mutation<{ addCatalogSourceAccount: WithAccounts | null }>(
            addCatalogSourceAccountMutation,
            { sourceId, input: change.input },
          )
          .toPromise()
          .catch(() => null);
        const returned = result?.data?.addCatalogSourceAccount;
        if (returned) {
          changed = true;
          const candidates = returned.accounts.filter(
            (item) =>
              !knownIds.has(item.id) &&
              item.label === change.input.label &&
              item.kind === change.input.kind &&
              item.enabled === change.input.enabled &&
              item.connections === change.input.connections,
          );
          for (const item of returned.accounts) knownIds.add(item.id);
          if (candidates.length === 1)
            return { kind: "saved", account: candidates[0] };
        }
        const refusal = refusalKey(result?.error);
        // A write whose response was lost may already have added the account.
        return refusal || refusedByServer(result?.error)
          ? { kind: "failed", errorKey: refusal ?? ACCOUNT_SAVE_ERROR }
          : { kind: "failed", errorKey: UNCONFIRMED, uncertain: true };
      },
    );
    next = { ...next, accounts: saved.rows };
    changed ||= saved.changed;
    if (!next.draft.id && !errorKey && !accounts.length) {
      errorKey = "catalogSources.accounts.required";
    }
  }

  return { editor: next, changed, errorKey, sourceUnconfirmed };
}
