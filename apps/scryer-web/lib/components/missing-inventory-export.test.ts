import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { setImmediate } from "node:timers/promises";
import test from "node:test";
import { isValidElement, type ReactElement } from "react";
import ts from "typescript";
import { missingInventoryExportErrorMessage } from "../utils/missing-inventory-export-error.ts";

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

const file = new URL(
  "../../components/views/missing-inventory-view.tsx",
  import.meta.url,
);
const code = ts.transpileModule(readFileSync(file, "utf8"), {
  compilerOptions: {
    module: ts.ModuleKind.CommonJS,
    jsx: ts.JsxEmit.ReactJSX,
  },
}).outputText;
const require = createRequire(import.meta.url);

for (const fails of [false, true]) {
  test(`switching tabs preserves an in-flight export that ${fails ? "fails" : "succeeds"}`, async (t) => {
    let state: unknown[];
    let index: number;
    let cleanup: (() => void) | undefined;
    const viewState: unknown[] = [];
    const exportState: unknown[] = [];
    const pending = Promise.withResolvers<Response>();
    const request = t.mock.fn((_url: string, init: RequestInit) => {
      assert.ok(init.signal);
      return pending.promise;
    });
    const saved = t.mock.fn();
    function useState(initial: unknown) {
      const slot = index++;
      const values = state;
      if (!(slot in values)) values[slot] = initial;
      return [values[slot], (value: unknown) => (values[slot] = value)];
    }
    const overrides: Record<string, unknown> = {
      react: {
        useState,
        useRef: (current: unknown) => useState({ current })[0],
        useEffect: (effect: () => () => void) => {
          cleanup ??= effect();
        },
      },
      urql: { useQuery: () => [{}, () => {}] },
      "@/components/ui/button": { Button: "button" },
      "@/components/ui/tabs": {
        Tabs: "tabs-root",
        TabsContent: "tabs-content",
        TabsList: "tabs-list",
        TabsTrigger: "tabs-trigger",
      },
      "@/components/views/wanted-view": { WantedPage: "wanted-page" },
      "@/lib/context/translate-context": {
        useTranslate: () => (key: string) => key,
      },
      "@/lib/facets/use-facets": {
        useFacets: () => ({ facets: [], ids: [], isVisible: () => false }),
      },
      "@/lib/graphql/urql-client": { scryerFetch: request },
      "@/lib/hooks/use-auth": {
        useSessionUser: () => undefined,
        getAuthToken: () => null,
      },
      "@/lib/runtime-config": { buildAppUrl: (url: string) => url },
      "@/lib/utils/missing-inventory-export-error": {
        missingInventoryExportErrorMessage,
      },
      "@/lib/utils/save-download-response": {
        saveDownloadFromRequest: async (
          _name: string,
          fetch: () => Promise<Response | undefined>,
        ) => {
          const response = await fetch();
          if (response) saved(response);
        },
      },
    };
    const module = { exports: {} as { MissingInventoryView: () => Element } };
    new Function("require", "module", "exports", code)(
      (id: string) => overrides[id] ?? (id.startsWith("@/") ? {} : require(id)),
      module,
      module.exports,
    );
    function render() {
      state = viewState;
      index = 0;
      const tree = module.exports.MissingInventoryView();
      const tabs = find(tree, (node) => node.type === "tabs-root")!;
      const panel = find(
        tabs,
        (node) =>
          node.type === "tabs-content" && node.props.value === "missing",
      )!;
      const mounted = tabs.props.value === "missing" || panel.props.forceMount;
      if (!mounted) {
        cleanup?.();
        return { tabs, panel };
      }
      const control = find(
        panel,
        (node) =>
          typeof node.type === "function" &&
          node.type.name === "InventoryExport",
      )!;
      state = exportState;
      index = 0;
      return {
        tabs,
        panel,
        exportUi: (control.type as (props: Element["props"]) => Element)(
          control.props,
        ),
      };
    }

    const initial = render();
    const start = find(initial.exportUi, (node) => node.type === "button")!;
    (start.props.onClick as () => void)();
    assert.equal(request.mock.callCount(), 1);
    const signal = request.mock.calls[0].arguments[1].signal;
    const switchTab = initial.tabs.props.onValueChange as (
      value: string,
    ) => void;
    switchTab("improvements");
    const hidden = render();
    assert.equal(
      signal?.aborted,
      false,
      "switching tabs must keep the request alive",
    );
    assert.equal(hidden.panel.props.hidden, true);
    assert.equal(
      find(
        hidden.panel,
        (node) =>
          typeof node.type === "function" &&
          node.type.name === "InventoryResults",
      ),
      undefined,
    );

    pending.resolve(
      fails
        ? Response.json({ reason: "HTTP_MISSING_EXPORT_BUSY" }, { status: 429 })
        : new Response("inventory"),
    );
    await setImmediate();
    switchTab("missing");
    const visible = render();
    const button = find(visible.exportUi, (node) => node.type === "button")!;
    assert.equal(button.props.disabled, false);
    assert.equal(saved.mock.callCount(), fails ? 0 : 1);
    assert.equal(
      find(visible.exportUi, (node) => node.props.role === "alert")?.props
        .children,
      fails ? "missingInventory.exportBusy" : undefined,
    );
    assert.equal(request.mock.callCount(), 1);
    cleanup?.();
  });
}
