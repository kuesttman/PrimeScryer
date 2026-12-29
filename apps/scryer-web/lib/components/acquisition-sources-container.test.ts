import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { setImmediate } from "node:timers/promises";
import { isValidElement, type ComponentProps, type ReactElement } from "react";
import ts from "typescript";
import type { ConfirmDialog } from "../../components/common/confirm-dialog";
import type { AcquisitionSourceEditor } from "../../components/views/settings/acquisition-source-dialogs";
import type { AcquisitionSourcesList } from "../../components/views/settings/acquisition-sources-list";
import * as documents from "../graphql/acquisition-sources.ts";
import * as graphQlErrors from "../graphql/error-message.ts";
import * as sourceErrors from "../utils/acquisition-source-error-message.ts";
import * as sources from "../utils/acquisition-sources.ts";
import { documentHidden } from "../utils/catalog-page-refresher.ts";

const require = createRequire(import.meta.url);
const stale = {
  graphQLErrors: [
    {
      message: "Changed elsewhere",
      extensions: {
        code: "VALIDATION_ERROR",
        reason: "ACQUISITION_SOURCE_STALE",
      },
    },
  ],
};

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

function setup(t: TestContext) {
  const cleanups: Array<() => void> = [];
  const browser = Object.assign(new EventTarget(), {
    visibilityState: "visible",
  });
  const previousDocument = Object.getOwnPropertyDescriptor(
    globalThis,
    "document",
  );
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    value: browser,
  });
  t.after(() => {
    cleanups.forEach((cleanup) => cleanup());
    if (previousDocument)
      Object.defineProperty(globalThis, "document", previousDocument);
    else Reflect.deleteProperty(globalThis, "document");
  });

  const rows: documents.AcquisitionSourceRow[] = ["a", "b"].map((id) => ({
    id,
    revision: 1,
    kind: "TORZNAB",
    nativeRef: `indexer-${id}`,
    name: id,
    enabled: true,
    requestLimit: null,
    windowSeconds: null,
    maxInFlight: null,
    downloadClientId: null,
    lastTest: null,
    reason: null,
  }));
  const list = {
    operation: { variables: { offset: 0 } },
    data: { acquisitionSources: { nodes: rows } },
    fetching: false,
    error: undefined as unknown,
  };
  const mutation = Promise.withResolvers<{ error?: unknown; data?: object }>();
  const reload = t.mock.fn(() => {
    list.fetching = true;
  });
  const mutate = t.mock.fn((_query: string, _variables: object) => ({
    toPromise: () => mutation.promise,
  }));
  const listQuery = t.mock.fn((_options: { pause: boolean }) => [list, reload]);
  const state: unknown[] = [];
  let cursor = 0;
  let changed = false;

  function useState(initial: unknown) {
    const index = cursor++;
    if (!(index in state))
      state[index] = typeof initial === "function" ? initial() : initial;
    return [
      state[index],
      (value: unknown) => {
        changed ||= !Object.is(value, state[index]);
        state[index] = value;
      },
    ];
  }

  const overrides: Record<string, unknown> = {
    react: {
      useState,
      useRef: (current: unknown) => useState(() => ({ current }))[0],
      useEffect: (effect: () => () => void) => {
        if (!cleanups.length) cleanups.push(effect());
      },
    },
    urql: {
      useClient: () => ({ mutation: mutate }),
      useQuery: (options: { query: string; pause: boolean }) =>
        options.query === documents.acquisitionSourcesQuery
          ? listQuery(options)
          : [{}],
    },
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
    "@/lib/graphql/acquisition-sources": documents,
    "@/lib/graphql/error-message": graphQlErrors,
    "@/lib/utils/acquisition-source-error-message": sourceErrors,
    "@/lib/utils/acquisition-sources": sources,
    "@/lib/utils/catalog-page-refresher": { documentHidden },
    "@/components/common/confirm-dialog": { ConfirmDialog: "confirm-dialog" },
    "@/components/ui/button": { Button: "button" },
    "@/components/views/settings/acquisition-source-dialogs": {
      AcquisitionSourceEditor: "source-editor",
      LinkAcquisitionSourceDialog: "link-editor",
    },
    "@/components/views/settings/acquisition-sources-list": {
      AcquisitionSourcesList: "source-list",
    },
  };
  const file = new URL(
    "../../components/containers/settings/settings-acquisition-sources-container.tsx",
    import.meta.url,
  );
  const code = ts.transpileModule(readFileSync(file, "utf8"), {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
    },
  }).outputText;
  const module = {
    exports: {} as {
      SettingsAcquisitionSourcesContainer: (props: {
        canCreate: boolean;
      }) => Element;
    },
  };
  new Function("require", "module", "exports", code)(
    (id: string) => overrides[id] ?? require(id),
    module,
    module.exports,
  );

  function render() {
    cursor = 0;
    changed = false;
    const tree = module.exports.SettingsAcquisitionSourcesContainer({
      canCreate: true,
    });
    // React restarts the render after a state change in the component itself.
    if (changed) {
      cursor = 0;
      return module.exports.SettingsAcquisitionSourcesContainer({
        canCreate: true,
      });
    }
    return tree;
  }

  return {
    rows,
    list,
    reload,
    mutate,
    mutation,
    listQuery,
    render,
    view() {
      return find(render(), (node) => node.type === "source-list")
        ?.props as ComponentProps<typeof AcquisitionSourcesList>;
    },
    visibility(value: string) {
      browser.visibilityState = value;
      browser.dispatchEvent(new Event("visibilitychange"));
    },
  };
}

const orderNotice = (node: Element) =>
  node.props.role === "status" &&
  node.props.children === "acquisitionSources.conflict";

test("a reorder conflict reloads the list and stays explained until the next action", async (t) => {
  const screen = setup(t);
  screen.view().onMove(screen.rows[0], screen.rows[1].id);
  assert.deepEqual(screen.mutate.mock.calls[0]?.arguments, [
    documents.reorderAcquisitionSourcesMutation,
    {
      order: [
        { id: "b", revision: 1 },
        { id: "a", revision: 1 },
      ],
    },
  ]);
  screen.mutation.resolve({ error: stale });
  await setImmediate();
  assert.equal(screen.reload.mock.callCount(), 1);
  assert.ok(find(screen.render(), orderNotice));

  screen.list.fetching = false;
  screen.list.error = new Error("synthetic read failure");
  assert.ok(find(screen.render(), orderNotice));
  screen.list.error = undefined;
  screen.list.data = {
    acquisitionSources: { nodes: [...screen.rows].reverse() },
  };
  assert.ok(find(screen.render(), orderNotice));
  assert.deepEqual(
    screen.view().ordered.map(({ id }) => id),
    ["b", "a"],
  );

  screen.view().onMove(screen.view().ordered[0], screen.rows[0].id);
  assert.equal(find(screen.render(), orderNotice), undefined);
});

test("an edit conflict stays in the editor and defers reload while the tab is hidden", async (t) => {
  const screen = setup(t);
  screen.view().onEdit(screen.rows[0]);
  function editor() {
    return find(screen.render(), (node) => node.type === "source-editor")
      ?.props as ComponentProps<typeof AcquisitionSourceEditor>;
  }
  editor().onSave({ name: "Renamed" });
  assert.deepEqual(screen.mutate.mock.calls[0]?.arguments, [
    documents.updateAcquisitionSourceMutation,
    { id: "a", input: { name: "Renamed" } },
  ]);
  screen.visibility("hidden");
  assert.equal(editor().visible, false);
  assert.equal(screen.listQuery.mock.calls.at(-1)?.arguments[0].pause, true);

  screen.mutation.resolve({ error: stale });
  await setImmediate();
  assert.equal(screen.reload.mock.callCount(), 0);
  assert.equal(editor().error, "acquisitionSources.editConflict");
  assert.equal(find(screen.render(), orderNotice), undefined);

  screen.visibility("visible");
  assert.equal(editor().visible, true);
  assert.equal(screen.listQuery.mock.calls.at(-1)?.arguments[0].pause, false);
  assert.equal(
    screen.reload.mock.callCount(),
    0,
    "urql resumes the paused query",
  );
  assert.equal(editor().error, "acquisitionSources.editConflict");
});

test("unlink waits for the dialog to close before moving focus and announcing success", async (t) => {
  const screen = setup(t);
  const focus = t.mock.fn();
  const group = find(
    screen.render(),
    (node) =>
      node.props.role === "group" &&
      node.props["aria-label"] === "settings.sources",
  );
  assert.ok(group);
  const groupRef = group.props.ref as { current: { focus: () => void } | null };
  groupRef.current = { focus };
  screen.view().onUnlink(screen.rows[0]);
  const dialog = find(
    screen.render(),
    (node) => node.type === "confirm-dialog",
  );
  assert.ok(dialog);
  const props = dialog.props as ComponentProps<typeof ConfirmDialog>;
  const unlink = props.onConfirm();
  screen.mutation.resolve({ data: { unlinkAcquisitionSource: true } });
  await unlink;

  assert.equal(focus.mock.callCount(), 0);
  assert.equal(
    find(screen.render(), (node) => node.type === "confirm-dialog"),
    undefined,
  );
  const close = new Event("close", { cancelable: true });
  props.onCloseAutoFocus?.(close);
  assert.equal(close.defaultPrevented, true);
  assert.equal(focus.mock.callCount(), 1);
  assert.ok(
    find(
      screen.render(),
      (node) =>
        node.props.role === "status" &&
        node.props.children === "acquisitionSources.unlinked",
    ),
  );
});

test("testing a disabled source is per row and announces the typed result", async (t) => {
  const screen = setup(t);
  screen.rows[0].enabled = false;
  screen.view().onTest(screen.rows[0]);
  screen.view().onTest(screen.rows[0]);
  assert.equal(screen.mutate.mock.callCount(), 1);
  assert.deepEqual(screen.mutate.mock.calls[0]?.arguments, [
    documents.testAcquisitionSourceMutation,
    { id: "a" },
  ]);
  assert.deepEqual([...screen.view().testing], ["a"]);
  screen.mutation.resolve({
    data: {
      testAcquisitionSource: {
        status: "REACHABLE",
      },
    },
  });
  await setImmediate();
  assert.equal(screen.view().testing.size, 0);
  assert.equal(screen.reload.mock.callCount(), 1);
  assert.ok(
    find(
      screen.render(),
      (node) =>
        node.props.role === "status" &&
        node.props.children === "acquisitionSources.testAnnouncement",
    ),
  );
});

test("a test failure names its source outside another source's editor", async (t) => {
  const screen = setup(t);
  screen.rows[0].name = "Fonte A";
  screen.view().onTest(screen.rows[0]);
  screen.view().onEdit(screen.rows[1]);
  screen.mutation.resolve({ error: stale });
  await setImmediate();

  const tree = screen.render();
  const editor = find(tree, (node) => node.type === "source-editor");
  assert.equal(editor?.props.visible, true);
  assert.equal(editor?.props.error, null);
  assert.equal(
    find(tree, (node) => node.props.role === "alert")?.props.children,
    "Fonte A · error.reason.ACQUISITION_SOURCE_STALE",
  );
});

test("a source row shows its last test with text, a symbol and a timestamp", (t) => {
  const screen = setup(t);
  const testedAt = "2026-01-01T10:20:30Z";
  const ordered = [
    {
      ...screen.rows[0],
      enabled: false,
      lastTest: { status: "RATE_LIMITED" as const, testedAt },
    },
    screen.rows[1],
  ];
  const overrides: Record<string, unknown> = {
    "@/components/common/decision-tag": { DecisionTag: "decision-tag" },
    "@/components/common/pointer-reorder-handle": {
      PointerReorderHandle: "reorder-handle",
    },
    "@/components/ui/button": { Button: "button" },
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
    "@/lib/context/ui-settings-context": { useUiDateTimeFormat: () => ({}) },
    "@/lib/utils/acquisition-source-error-message": sourceErrors,
    "@/lib/utils/acquisition-sources": sources,
    "@/lib/utils/date-format": { formatUiDateTime: (value: string) => value },
  };
  const file = new URL(
    "../../components/views/settings/acquisition-sources-list.tsx",
    import.meta.url,
  );
  const code = ts.transpileModule(readFileSync(file, "utf8"), {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
    },
  }).outputText;
  const module = {
    exports: {} as { AcquisitionSourcesList: typeof AcquisitionSourcesList },
  };
  new Function("require", "module", "exports", code)(
    (id: string) => overrides[id] ?? require(id),
    module,
    module.exports,
  );

  const view = module.exports.AcquisitionSourcesList({
    ...screen.view(),
    ordered,
    testing: new Set(["b"]),
  });
  const tag = find(
    view,
    (node) =>
      node.type === "decision-tag" &&
      node.props.label === "acquisitionSources.testRateLimited",
  );
  assert.equal(tag?.props.symbol, "dash");
  assert.equal(
    find(view, (node) => node.type === "time")?.props.dateTime,
    testedAt,
  );
  assert.equal(
    find(
      view,
      (node) => node.props["aria-label"] === "acquisitionSources.test · a",
    )?.props["aria-disabled"],
    false,
  );
  const running = find(
    view,
    (node) => node.props["aria-label"] === "setup.testing · b",
  );
  assert.equal(running?.props["aria-disabled"], true);
  assert.equal(running?.props["aria-busy"], true);
});
