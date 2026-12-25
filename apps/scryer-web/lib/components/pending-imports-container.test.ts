import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import test from "node:test";
import ts from "typescript";

const require = createRequire(import.meta.url);
const webRoot = path.resolve(import.meta.dirname, "../..");

type Request = {
  query: string;
  variables: Record<string, unknown>;
  resolve: (result: unknown) => void;
};
type Element = { type: unknown; props: Record<string, unknown> };

const library = (id: string, slug: string) => ({ id, name: id, slug });

function queueItem(id: string) {
  return {
    id,
    libraryId: "library-1",
    facet: "ANIME",
    status: "PENDING",
    titleId: "title-1",
    titleName: "Example Show",
    titleSlug: "example-show",
    displayName: `Example Show ${id}`,
    path: `/media/anime/Example Show/${id}.mkv`,
    query: "Example Show",
    reason: "episode_lookup_failed",
    searchAttempts: [],
    createdAt: "2026-01-02T03:04:05Z",
  };
}

function queuePage(ids: string[], totalCount = ids.length) {
  return {
    data: { pendingImports: { totalCount, items: ids.map(queueItem) } },
  };
}

async function settle() {
  for (let index = 0; index < 10; index += 1) {
    await Promise.resolve();
  }
}

// A module whose every export is its own name: enough for components, icons
// and GraphQL documents, which the container only passes along.
function named(): Record<string, string> {
  return new Proxy(
    {},
    { get: (_target, name) => (typeof name === "string" ? name : undefined) },
  );
}

// Runs the real container with a minimal hook runtime: state and refs persist
// across renders, and memos, callbacks and effects only re-run when their
// dependencies change, so each render issues exactly the reads React would.
function mountContainer() {
  const slots: unknown[] = [];
  let cursor = 0;
  let dirty = false;
  let pendingEffects: Array<() => void> = [];
  const cleanups = new Map<number, () => void>();
  const depsChanged = (index: number, deps: unknown[] | undefined) => {
    const previous = slots[index] as { deps?: unknown[] } | undefined;
    return (
      previous === undefined ||
      deps === undefined ||
      previous.deps === undefined ||
      deps.length !== previous.deps.length ||
      deps.some(
        (value, position) => !Object.is(value, previous.deps?.[position]),
      )
    );
  };
  const react = {
    memo: (component: unknown) => component,
    useState(initial: unknown) {
      const index = cursor++;
      if (!(index in slots)) {
        const slot: { value: unknown; set?: (next: unknown) => void } = {
          value: typeof initial === "function" ? initial() : initial,
        };
        // As in React, setting the value a state already holds renders
        // nothing, and the setter keeps its identity.
        slot.set = (next: unknown) => {
          const value = typeof next === "function" ? next(slot.value) : next;
          if (Object.is(value, slot.value)) return;
          slot.value = value;
          dirty = true;
        };
        slots[index] = slot;
      }
      const slot = slots[index] as { value: unknown; set: unknown };
      return [slot.value, slot.set];
    },
    useRef(initial: unknown) {
      const index = cursor++;
      if (!(index in slots)) slots[index] = { current: initial };
      return slots[index];
    },
    useMemo(factory: () => unknown, deps?: unknown[]) {
      const index = cursor++;
      if (depsChanged(index, deps)) slots[index] = { deps, value: factory() };
      return (slots[index] as { value: unknown }).value;
    },
    useCallback(callback: unknown, deps?: unknown[]) {
      return react.useMemo(() => callback, deps);
    },
    useEffect(effect: () => void | (() => void), deps?: unknown[]) {
      const index = cursor++;
      if (!depsChanged(index, deps)) return;
      slots[index] = { deps };
      pendingEffects.push(() => {
        cleanups.get(index)?.();
        const cleanup = effect();
        if (typeof cleanup === "function") cleanups.set(index, cleanup);
        else cleanups.delete(index);
      });
    },
    useEffectEvent(handler: (...args: unknown[]) => unknown) {
      const index = cursor++;
      if (!(index in slots)) {
        const slot = {
          latest: handler,
          stable: (...args: unknown[]) => slot.latest(...args),
        };
        slots[index] = slot;
      }
      const slot = slots[index] as { latest: unknown; stable: unknown };
      slot.latest = handler;
      return slot.stable;
    },
    useId: () => "fixture-id",
  };

  const requests: Request[] = [];
  const client = {
    query(query: string, variables: Record<string, unknown>) {
      return {
        toPromise: () =>
          new Promise((resolve) => {
            requests.push({ query, variables, resolve });
          }),
      };
    },
    mutation() {
      throw new Error("this test makes no mutation");
    },
  };
  // The router hands back the same objects between navigations.
  const searchParams = new URLSearchParams();
  const setSearchParams = () => {};
  const setGlobalStatus = () => {};
  const translate = (key: string) => key;
  const dismissFacetReviewToasts = () => {};

  const overrides: Record<string, unknown> = {
    react,
    urql: { useClient: () => client },
    "react-router": {
      useSearchParams: () => [searchParams, setSearchParams],
    },
    "lucide-react": named(),
    "@/lib/context/global-status-context": {
      useGlobalStatus: () => setGlobalStatus,
    },
    "@/lib/context/library-scan-progress-context": {
      useLibraryScanProgress: () => ({ dismissFacetReviewToasts }),
    },
    "@/lib/context/translate-context": { useTranslate: () => translate },
    "@/lib/facets/registry": { facetForView: () => ({ id: "anime" }) },
    "@/lib/graphql/mutations": named(),
    "@/lib/graphql/queries": named(),
    "@/lib/graphql/urql-client": {
      isAbortError: () => false,
      makeAbortableFetch: () => undefined,
    },
    "@/lib/graphql/error-message": {
      hasGraphQlErrorReason: () => false,
      userFacingGraphQlErrorMessage: (_error: unknown, fallback: string) =>
        fallback,
    },
    "@/lib/types": { pendingImportFacetValueForView: () => "ANIME" },
    "@/lib/events/navigation-badges": {
      dispatchNavigationBadgesRefresh: () => {},
    },
    "@/lib/utils/routing": {
      buildOverviewDetailPath: (...parts: Array<string | null>) =>
        parts.map((part) => part ?? "-").join("/"),
    },
    "@/lib/utils/episode-title": { episodeTitleOrTba: () => "" },
    "@/lib/utils/metadata-result-external-ids": {
      metadataResultExternalIds: () => [],
    },
  };

  // Everything else the container imports from `lib` is pure and runs for
  // real, the library filter above all: its result is what the queue request
  // depends on.
  const loaded = new Map<string, Record<string, unknown>>();
  function load(file: string): Record<string, unknown> {
    const cached = loaded.get(file);
    if (cached) return cached;
    const module = { exports: {} as Record<string, unknown> };
    loaded.set(file, module.exports);
    const code = ts.transpileModule(readFileSync(file, "utf8"), {
      compilerOptions: {
        module: ts.ModuleKind.CommonJS,
        target: ts.ScriptTarget.ES2022,
        jsx: ts.JsxEmit.ReactJSX,
      },
    }).outputText;
    const localRequire = (id: string): unknown => {
      if (id in overrides) return overrides[id];
      if (id.startsWith("@/components/")) return named();
      if (!id.startsWith("@/") && !id.startsWith(".")) return require(id);
      const base = id.startsWith("@/")
        ? path.join(webRoot, id.slice(2))
        : path.resolve(path.dirname(file), id);
      const resolved = [base, `${base}.ts`, `${base}.tsx`].find(
        (candidate) => path.extname(candidate) !== "" && existsSync(candidate),
      );
      assert.ok(resolved, `unexpected import ${id}`);
      return load(resolved);
    };
    new Function("require", "module", "exports", code)(
      localRequire,
      module,
      module.exports,
    );
    loaded.set(file, module.exports);
    return module.exports;
  }

  const container = load(
    path.join(webRoot, "components/containers/pending-imports-container.tsx"),
  ).PendingImportsContainer as (props: object) => Element;
  const props = { view: "anime", onNavigateBackToOverview: () => {} };

  // One commit: render until no effect or handler has left state to apply.
  const render = (): Element => {
    for (let pass = 0; ; pass += 1) {
      assert.ok(pass < 50, "the container keeps re-rendering");
      dirty = false;
      cursor = 0;
      pendingEffects = [];
      const tree = container(props);
      const effects = pendingEffects;
      pendingEffects = [];
      effects.forEach((effect) => effect());
      if (!dirty) return tree;
    }
  };
  const unmount = () => {
    cleanups.forEach((cleanup) => cleanup());
    cleanups.clear();
  };
  const queueReads = () =>
    requests.filter((request) => request.query === "pendingImportsQuery");
  const answer = (request: Request, result: unknown) => {
    request.resolve(result);
    return settle();
  };

  return {
    render,
    unmount,
    queueReads,
    answer,
    libraryRequests: () =>
      requests.filter((request) => request.query === "librariesQuery"),
  };
}

function elements(node: unknown, found: Element[] = []): Element[] {
  if (Array.isArray(node)) {
    for (const child of node) elements(child, found);
  } else if (node && typeof node === "object" && "props" in node) {
    const element = node as Element;
    found.push(element);
    elements(element.props.children, found);
  }
  return found;
}

function only(tree: Element, match: (element: Element) => boolean): Element {
  const matches = elements(tree).filter(match);
  assert.equal(matches.length, 1, "exactly one matching element");
  return matches[0];
}

const statuses = (reads: Request[]) =>
  reads.map((read) => `${read.variables.status}@${read.variables.offset}`);

for (const order of ["while the queue is still loading", "after the queue"]) {
  test(`the library list arriving ${order} does not read the queue again`, async (t) => {
    const screen = mountContainer();
    t.after(screen.unmount);

    screen.render();
    assert.equal(screen.libraryRequests().length, 1);
    assert.deepEqual(statuses(screen.queueReads()), ["PENDING@0", "IGNORED@0"]);
    const [pending, ignored] = screen.queueReads();
    const answerQueue = async () => {
      await screen.answer(pending, queuePage(["pending-1"]));
      await screen.answer(ignored, queuePage([]));
      screen.render();
    };

    if (order === "after the queue") await answerQueue();
    await screen.answer(screen.libraryRequests()[0], {
      data: { libraries: [library("library-1", "anime-library")] },
    });
    const withLibraries = screen.render();
    if (order !== "after the queue") await answerQueue();

    assert.deepEqual(
      statuses(screen.queueReads()),
      ["PENDING@0", "IGNORED@0"],
      "one read per status for the whole page open",
    );
    // The filter and the rows still learn about the libraries.
    const filter = only(
      withLibraries,
      (element) => element.type === "LibraryMultiSelect",
    );
    assert.equal((filter.props.libraries as unknown[]).length, 1);
  });
}

test("the known-title link takes the library slug at render, without a new read", async (t) => {
  const screen = mountContainer();
  t.after(screen.unmount);

  screen.render();
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["pending-1"]));
  await screen.answer(ignored, queuePage([]));
  const card = (tree: Element) =>
    only(tree, (element) => element.type === "PendingImportCard");

  // Until the libraries are known the link falls back to the title id.
  assert.equal(
    card(screen.render()).props.knownTitleHref,
    "anime/-/example-show?id=title-1",
  );

  await screen.answer(screen.libraryRequests()[0], {
    data: { libraries: [library("library-1", "anime-library")] },
  });
  assert.equal(
    card(screen.render()).props.knownTitleHref,
    "anime/anime-library/example-show",
  );
  assert.equal(screen.queueReads().length, 2);
});

test("changing the library filter, the page or retrying still reads the queue", async (t) => {
  const screen = mountContainer();
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], {
    data: {
      libraries: [
        library("library-1", "anime-library"),
        library("library-2", "second-library"),
      ],
    },
  });
  let [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["pending-1"], 120));
  await screen.answer(ignored, queuePage([]));
  let tree = screen.render();
  assert.equal(screen.queueReads().length, 2);

  // Library filter: both lists are read again, with the new filter.
  const filter = only(tree, (element) => element.type === "LibraryMultiSelect");
  (filter.props.onSelectedLibraryIdsChange as (ids: string[]) => void)([
    "library-2",
  ]);
  screen.render();
  assert.equal(screen.queueReads().length, 4);
  [pending, ignored] = screen.queueReads().slice(2);
  assert.deepEqual(pending.variables.libraryIds, ["library-2"]);
  assert.deepEqual(ignored.variables.libraryIds, ["library-2"]);
  await screen.answer(pending, queuePage(["pending-1"], 120));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();

  // Next page: only the list that moved is read.
  const next = only(
    tree,
    (element) =>
      element.type === "Button" &&
      element.props.children === "pendingImports.next",
  );
  (next.props.onClick as () => void)();
  screen.render();
  assert.deepEqual(statuses(screen.queueReads().slice(4)), ["PENDING@50"]);

  // A failed read offers a retry, and the retry reads.
  await screen.answer(screen.queueReads()[4], { error: new Error("offline") });
  tree = screen.render();
  const retry = only(
    tree,
    (element) => element.props.id === "pending-import-load-retry",
  );
  (retry.props.onClick as () => void)();
  screen.render();
  assert.deepEqual(statuses(screen.queueReads().slice(5)), [
    "PENDING@50",
    "IGNORED@0",
  ]);
});
