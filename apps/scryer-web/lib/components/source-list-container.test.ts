import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { isValidElement, type ComponentProps, type ReactElement } from "react";
import ts from "typescript";
import type { SourceList } from "../../components/views/settings/source-list";
import type { SourceProgramDialog } from "../../components/views/settings/source-program-dialog";
import * as documents from "../graphql/source-list.ts";
import * as sourceList from "../utils/source-list.ts";

const require = createRequire(import.meta.url);

type Element = ReactElement<Record<string, unknown>>;

function find(
  tree: unknown,
  match: (node: Element) => boolean,
): Element | undefined {
  if (Array.isArray(tree)) {
    for (const child of tree) {
      const found = find(child, match);
      if (found) return found;
    }
  }
  if (!isValidElement<Element["props"]>(tree)) return;
  return match(tree) ? tree : find(tree.props.children, match);
}

const row = (
  kind: documents.ListedSourceKind,
  state: documents.ListedSourceState = "READY",
): documents.ListedSource => ({
  id: `${kind}:a`,
  kind,
  name: kind,
  account: null,
  enabled: true,
  state,
  validUntil: null,
  daysLeft: null,
  serverId: null,
});

function setup(t: TestContext, nodes: documents.ListedSource[] | null) {
  const list = {
    data: nodes && {
      unifiedAcquisitionSources: { nodes, truncated: false },
    },
    fetching: !nodes,
    stale: false,
    error: undefined as unknown,
  };
  const mutation = Promise.withResolvers<{ error?: unknown; data?: object }>();
  const reload = t.mock.fn();
  const mutate = t.mock.fn((_query: string, _variables: object) => ({
    toPromise: () => mutation.promise,
  }));
  const state: unknown[] = [];
  let cursor = 0;
  function useState(initial: unknown) {
    const index = cursor++;
    if (!(index in state))
      state[index] = typeof initial === "function" ? initial() : initial;
    return [state[index], (value: unknown) => (state[index] = value)];
  }
  const overrides: Record<string, unknown> = {
    react: {
      useState,
      useRef: (current: unknown) => useState(() => ({ current }))[0],
      useEffect: () => {},
    },
    urql: {
      useClient: () => ({ mutation: mutate }),
      useQuery: () => [list, reload],
    },
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
    "@/lib/graphql/source-list": documents,
    "@/lib/utils/source-list": sourceList,
    "@/lib/utils/catalog-page-refresher": { documentHidden: () => false },
    "@/components/common/confirm-dialog": { ConfirmDialog: "confirm-dialog" },
    "@/components/ui/button": { Button: "button" },
    "@/components/views/settings/source-list": { SourceList: "source-list" },
    "@/components/views/settings/source-program-dialog": {
      SourceProgramDialog: "program-dialog",
    },
  };
  const code = ts.transpileModule(
    readFileSync(
      new URL(
        "../../components/containers/settings/settings-source-list-container.tsx",
        import.meta.url,
      ),
      "utf8",
    ),
    {
      compilerOptions: {
        module: ts.ModuleKind.CommonJS,
        jsx: ts.JsxEmit.ReactJSX,
      },
    },
  ).outputText;
  const module = {
    exports: {} as {
      SettingsSourceListContainer: (props: {
        canManageCatalogSettings: boolean;
      }) => Element;
    },
  };
  new Function("require", "module", "exports", code)(
    (id: string) => overrides[id] ?? require(id),
    module,
    module.exports,
  );
  const render = (canManageCatalogSettings = true) => {
    cursor = 0;
    return module.exports.SettingsSourceListContainer({
      canManageCatalogSettings,
    });
  };
  return {
    list,
    mutation,
    mutate,
    reload,
    render,
    shows: (key: string, catalog = true) =>
      !!find(render(catalog), (node) => node.props.children === key),
    view: () =>
      find(render(), (node) => node.type === "source-list")
        ?.props as ComponentProps<typeof SourceList>,
    dialog: () =>
      find(render(), (node) => node.type === "program-dialog")
        ?.props as ComponentProps<typeof SourceProgramDialog>,
  };
}

test("a move across kinds is saved, announced and read back", async (t) => {
  const nodes = [row("PLAYLIST", "EXPIRED"), row("TELEGRAM"), row("INDEXER")];
  const screen = setup(t, nodes);
  screen.view().onMove(nodes[2], nodes[0].id);
  assert.deepEqual(screen.mutate.mock.calls[0]?.arguments, [
    documents.moveListedSourceMutation,
    { id: "INDEXER:a", targetId: "PLAYLIST:a" },
  ]);
  assert.equal(screen.view().busy, true);
  screen.mutation.resolve({ data: { moveUnifiedAcquisitionSource: true } });
  await setImmediate();
  assert.equal(screen.reload.mock.callCount(), 1);
  assert.ok(screen.shows("acquisitionSources.moved"));
  assert.equal(screen.view().busy, false);
});

test("a source removed elsewhere is explained and the list is read again", async (t) => {
  const nodes = [row("PLAYLIST"), row("INDEXER")];
  const screen = setup(t, nodes);
  screen.view().onMove(nodes[1], nodes[0].id);
  screen.mutation.resolve({
    error: {
      graphQLErrors: [
        {
          message: "",
          extensions: { code: "NOT_FOUND", reason: "SOURCE_LIST_NOT_FOUND" },
        },
      ],
    },
  });
  await setImmediate();
  assert.ok(screen.shows("error.reason.SOURCE_LIST_NOT_FOUND"));
  assert.equal(screen.reload.mock.callCount(), 1);
});

test("a program is edited on the list itself", async (t) => {
  const program = row("PROGRAM", "NO_PROGRAM");
  const screen = setup(t, [program]);
  screen.view().onEditProgram(program);
  const input = {
    name: "Renamed",
    enabled: true,
    validUntil: null,
    serverId: null,
  };
  screen.dialog().onSave(input);
  assert.deepEqual(screen.mutate.mock.calls[0]?.arguments, [
    documents.updateSourceProgramMutation,
    { id: program.id, input },
  ]);
  screen.mutation.resolve({ data: { updateAcquisitionSourceProgram: true } });
  await setImmediate();
  assert.equal(screen.dialog(), undefined);
});

test("loading, empty and failed lists each say so", (t) => {
  assert.ok(setup(t, null).shows("label.loading"));
  const empty = setup(t, []);
  assert.ok(empty.shows("sourceList.empty"));
  empty.list.error = new Error("synthetic read failure");
  assert.ok(!empty.shows("sourceList.empty"));
  assert.ok(empty.shows("label.retry"));
});

test("the screen says that the order changes nothing yet, and what it hides", (t) => {
  const screen = setup(t, [row("INDEXER")]);
  assert.ok(screen.shows("sourceList.orderNote"));
  assert.ok(!screen.shows("sourceList.hiddenKinds"));
  assert.ok(screen.shows("sourceList.hiddenKinds", false));
});
