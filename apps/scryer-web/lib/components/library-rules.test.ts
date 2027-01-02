import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { fileURLToPath } from "node:url";
import {
  createElement,
  isValidElement,
  type Context,
  type ReactElement,
} from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ts from "typescript";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import * as documents from "../graphql/library-rules.ts";
import { interpolate } from "../i18n/types.ts";
import en from "../i18n/locales/en.ts";
import * as guard from "../utils/library-navigation-guard.ts";
import * as rules from "../utils/library-rules.ts";
import * as messages from "../utils/library-rules-error-message.ts";

const require = createRequire(import.meta.url);
type Element = ReactElement<Record<string, unknown>>;
type Result = { data?: unknown; error?: unknown };

function formats(
  changes: Partial<rules.FormatRules> = {},
  source: rules.RuleSource = "DEFAULT",
): rules.FormatRules {
  return {
    containers: { value: ["MKV", "MP4"], source },
    videoCodecs: { value: ["H.264"], source },
    audioCodecs: { value: ["AAC"], source },
    audioScope: { value: "PRIMARY", source },
    preferredContainer: { value: "MP4", source },
    seasonContainer: { value: "MAJORITY", source },
    tieContainer: { value: "MP4", source },
    ...changes,
  };
}

const refusal = (reason: string) => ({
  graphQLErrors: [
    {
      message: "server sentence",
      extensions: { code: "VALIDATION_ERROR", reason },
    },
  ],
});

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

/** Runs the page one render at a time, with every server answer in hand. */
function setup(t: TestContext, canManageCatalogSettings = true) {
  const state: unknown[] = [];
  const deps: (unknown[] | undefined)[] = [];
  const cleanups: (void | (() => void))[] = [];
  let effects: (() => void)[] = [];
  let cursor = 0;
  const cell = (initial: () => unknown) => {
    const index = cursor++;
    if (!(index in state)) state[index] = initial();
    return index;
  };
  const answers: ((result: Result) => void)[] = [];
  const request = () => ({
    toPromise: () =>
      new Promise<Result>((resolve) => {
        answers.push(resolve);
      }),
  });
  const query = t.mock.fn((_query: string, _variables: object) => request());
  const mutation = t.mock.fn((_query: string, _variables: object) => request());
  const client = { query, mutation };
  const blocker = { state: "unblocked" };
  const useBlocker = t.mock.fn((_blocks: boolean) => blocker);

  const overrides: Record<string, unknown> = {
    react: {
      useState(initial: unknown) {
        const index = cell(() => initial);
        return [
          state[index],
          (value: unknown) => {
            state[index] = value;
          },
        ];
      },
      useReducer(
        reducer: (state: unknown, action: unknown) => unknown,
        arg: unknown,
        init: (arg: unknown) => unknown,
      ) {
        const index = cell(() => init(arg));
        return [
          state[index],
          (action: unknown) => {
            state[index] = reducer(state[index], action);
          },
        ];
      },
      useRef: (current: unknown) => state[cell(() => ({ current }))],
      useCallback: (callback: unknown) => callback,
      useEffect(effect: () => void | (() => void), next?: unknown[]) {
        const index = cell(() => null);
        const previous = deps[index];
        if (previous && next?.every((value, at) => value === previous[at]))
          return;
        deps[index] = next;
        effects.push(() => {
          cleanups[index]?.();
          cleanups[index] = effect();
        });
      },
    },
    urql: {
      useClient: () => client,
      useQuery: () => [
        {
          data: { libraries: [{ id: "kids", name: "Kids", facet: "SERIES" }] },
        },
        () => {},
      ],
    },
    "react-router": { useBlocker, useBeforeUnload: () => {} },
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
    "@/lib/context/global-status-context": { useGlobalStatus: () => () => {} },
    "@/lib/graphql/library-rules": documents,
    "@/lib/utils/library-navigation-guard": guard,
    "@/lib/utils/library-rules": rules,
    "@/lib/utils/library-rules-error-message": messages,
    "@/lib/facets/registry": { facetById: () => undefined },
    "@/lib/facets/style": {},
    "@/lib/facets/use-facets": {},
    "@/components/common/confirm-dialog": { ConfirmDialog: "confirm-dialog" },
    "@/components/ui/badge": { Badge: "badge" },
    "@/components/ui/button": { Button: "button" },
    "@/components/ui/select": {},
    "@/components/views/settings/library-rules/related-settings": {
      RelatedSettings: "related-settings",
    },
    "@/components/views/settings/library-rules/rules-form": {
      LibraryRulesForm: "rules-form",
      LibraryRulesSkeleton: "rules-skeleton",
      RULE_FIELD_LABELS: { preferredContainer: "preferred" },
      ruleProblemText: () => "not accepted",
    },
  };
  const source = readFileSync(
    new URL(
      "../../components/containers/settings/settings-library-rules-container.tsx",
      import.meta.url,
    ),
    "utf8",
  );
  const code = ts.transpileModule(source, {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ESNext,
      jsx: ts.JsxEmit.ReactJSX,
    },
  }).outputText;
  const exports = {} as {
    SettingsLibraryRulesContainer: (props: object) => Element;
  };
  new Function("require", "exports", code)(
    (id: string) => overrides[id] ?? require(id),
    exports,
  );

  const outer = exports.SettingsLibraryRulesContainer({
    canManageCatalogSettings,
    canManageSystemSettings: true,
  });
  function render(): Element {
    cursor = 0;
    const page = outer.type as unknown as (props: object) => Element;
    const tree = page(outer.props);
    const due = effects;
    effects = [];
    due.forEach((run) => run());
    return tree;
  }
  const named = (type: string) => (node: Element) => {
    const component = node.type as string | { name?: string };
    return component === type || (component as { name?: string }).name === type;
  };
  return {
    outer,
    render,
    query,
    mutation,
    useBlocker,
    part: (type: string) => find(render(), named(type)),
    button: (label: string) =>
      find(
        render(),
        (node) =>
          node.type === "button" &&
          [node.props.children].flat().includes(label),
      ),
    async answer(result: Result) {
      answers.shift()!(result);
      await new Promise(setImmediate);
    },
  };
}

const read = (revision: string, own: rules.FormatRules) => ({
  data: { rules: { revision, formats: own } },
});
const edit = (form: Element | undefined, draft: rules.RulesDraft) =>
  (form!.props.onEdit as (draft: rules.RulesDraft) => void)(draft);
const click = (button: Element | undefined) =>
  (button!.props.onClick as () => void)();

test("without the permission the page says so and asks the server nothing", (t) => {
  const page = setup(t, false);
  assert.equal(page.outer.props.children, "status.permissionDenied");
  assert.equal(page.query.mock.callCount(), 0);
});

test("the page loads, saves only what changed and keeps quiet about equal values", async (t) => {
  const page = setup(t);
  assert.ok(page.part("rules-skeleton"));
  assert.deepEqual(page.query.mock.calls[0].arguments[1], {
    scope: {},
    parent: {},
    hasParent: false,
  });
  await page.answer(read("r1", formats()));

  edit(page.part("rules-form"), { containers: ["MP4", "MKV"] });
  assert.equal(page.button("label.save"), undefined);
  assert.equal(page.useBlocker.mock.calls.at(-1)?.arguments[0], false);

  edit(page.part("rules-form"), { audioScope: "ANY" });
  const save = page.button("label.save");
  assert.equal(page.useBlocker.mock.calls.at(-1)?.arguments[0], true);
  click(save);
  click(save);
  assert.equal(page.mutation.mock.callCount(), 1);
  assert.deepEqual(page.mutation.mock.calls[0].arguments[1], {
    input: {
      scope: {},
      expectedRevision: "r1",
      formats: { audioScope: "ANY" },
    },
  });
  await page.answer(
    read("r2", formats({ audioScope: { value: "ANY", source: "GLOBAL" } })),
  );
  assert.equal(page.button("label.save"), undefined);
  assert.equal(page.query.mock.callCount(), 1);
});

test("a stale save keeps the edits through the reload and sends the new revision", async (t) => {
  const page = setup(t);
  page.render();
  await page.answer(read("r1", formats()));
  edit(page.part("rules-form"), { videoCodecs: ["AV1"] });
  click(page.button("label.save"));
  await page.answer({ error: refusal("LIBRARY_RULES_STALE_REVISION") });

  const notice = page.part("ConflictNotice");
  assert.equal(notice?.props.stale, true);
  assert.equal(page.button("label.save")?.props.disabled, true);
  (notice!.props.onReload as () => void)();
  // The form stays on screen while the new values are read.
  assert.ok(page.part("rules-form"));
  await page.answer(
    read("r2", formats({ videoCodecs: { value: ["VP9"], source: "GLOBAL" } })),
  );
  assert.equal(page.part("ConflictNotice")?.props.stale, false);
  click(page.button("label.save"));
  assert.deepEqual(page.mutation.mock.calls[1].arguments[1], {
    input: {
      scope: {},
      expectedRevision: "r2",
      formats: { videoCodecs: ["AV1"] },
    },
  });
});

test("the save bar names the field that holds the save back", async (t) => {
  const page = setup(t);
  page.render();
  await page.answer(read("r1", formats()));
  edit(page.part("rules-form"), { containers: ["MKV"] });
  const status = () =>
    find(page.render(), (node) => node.props.role === "status")?.props.children;
  assert.equal(page.button("label.save")?.props.disabled, true);
  assert.equal(status(), "preferred: not accepted");
  edit(page.part("rules-form"), {
    preferredContainer: "MKV",
    tieContainer: "MKV",
  });
  assert.equal(page.button("label.save")?.props.disabled, false);
  assert.equal(status(), "settings.libraryUnsavedChanges");
});

test("a failed read can be retried", async (t) => {
  const page = setup(t);
  page.render();
  await page.answer({ error: refusal("LIBRARY_RULES_SCOPE_NOT_FOUND") });
  const line = page.part("ErrorLine");
  assert.equal(line?.props.message, "libraryRules.refusal.scopeNotFound");
  (line!.props.retry as () => void)();
  assert.ok(page.part("rules-skeleton"));
  await page.answer(read("r1", formats()));
  assert.ok(page.part("rules-form"));
});

test("leaving a scope with edits asks first, and a library falls back to its type", async (t) => {
  const page = setup(t);
  page.render();
  await page.answer(read("r1", formats()));
  edit(page.part("rules-form"), { audioScope: "ANY" });
  const kids = { kind: "LIBRARY", libraryId: "kids", facet: "SERIES" };
  (page.part("ScopePicker")!.props.onPick as (scope: object) => void)(kids);
  const dialog = page.part("confirm-dialog");
  assert.equal(dialog?.props.open, true);
  assert.equal(page.query.mock.callCount(), 1);
  (dialog!.props.onConfirm as () => void)();
  page.render();
  assert.deepEqual(page.query.mock.calls[1].arguments[1], {
    scope: { libraryId: "kids" },
    parent: { facet: "SERIES" },
    hasParent: true,
  });
});

test("each field shows its origin, what it can go back to and what is wrong", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    envFile: false,
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const view = (await server.ssrLoadModule(
      "/components/views/settings/library-rules/rules-form.tsx",
    )) as typeof import("../../components/views/settings/library-rules/rules-form");
    const { TranslateContext } = (await server.ssrLoadModule(
      "/lib/context/translate-context.tsx",
    )) as { TranslateContext: Context<Translate | null> };
    const rows = (state: rules.RulesState) => {
      const html = renderToStaticMarkup(
        createElement(
          TranslateContext.Provider,
          { value: (key, values) => interpolate(en[key] ?? key, values) },
          createElement(view.LibraryRulesForm, {
            state,
            scopeName: (facet) => (facet ? "Series" : "General"),
            onEdit: () => {},
          }),
        ),
      );
      return Object.fromEntries(
        html
          .split('data-rule="')
          .slice(1)
          .map((row) => [row.slice(0, row.indexOf('"')), row]),
      );
    };
    const opened: rules.RulesState = {
      ...rules.initialRulesState({
        kind: "LIBRARY",
        libraryId: "kids",
        facet: "SERIES",
      }),
      loading: false,
      rules: {
        revision: "r1",
        formats: formats({
          containers: { value: ["MKV", "OGM"], source: "LIBRARY" },
          videoCodecs: { value: ["H.264"], source: "FACET" },
          audioCodecs: { value: ["AAC"], source: "GLOBAL" },
        }),
      },
      inherited: formats(),
    };
    const shown = rows(opened);
    assert.ok(shown.containers.includes(en["libraryRules.own"]));
    assert.ok(shown.containers.includes('aria-label="Inherit again: '));
    // A saved code this client does not offer stays visible and removable.
    assert.ok(shown.containers.includes('aria-label="Remove: OGM"'));
    assert.ok(shown.videoCodecs.includes("Inherited: Series"));
    assert.ok(!shown.videoCodecs.includes("Inherit again"));
    assert.ok(shown.audioCodecs.includes("Inherited: General"));
    assert.ok(shown.audioScope.includes(en["libraryRules.default"]));
    assert.ok(shown.tieContainer.includes('aria-invalid="true"'));
    assert.ok(shown.tieContainer.includes("MP4 is not among"));

    const edited = rows({
      ...opened,
      draft: { containers: null, videoCodecs: [] },
      changedElsewhere: ["videoCodecs"],
    });
    assert.ok(edited.containers.includes('aria-label="Undo: Containers"'));
    assert.ok(edited.containers.includes('aria-label="Remove: MP4"'));
    assert.ok(edited.videoCodecs.includes(en["libraryRules.empty"]));
    assert.ok(edited.videoCodecs.includes("Saved now: H.264"));

    const saving = rows({ ...opened, saving: true });
    for (const row of Object.values(saving))
      assert.ok(!/<button(?![^>]*disabled)/.test(row), row);
  } finally {
    await server.close();
  }
});
