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

const grant = (libraryId: string, ...permissions: string[]) => ({
  libraryId,
  permissions,
});
const fullAccess = {
  appPermissions: [],
  libraryPermissions: ["library-1", "library-2"].map((id) =>
    grant(id, "RESOLVE_IMPORTS", "MANAGE_TITLES"),
  ),
};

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

// A file of a known series that still needs its episode: review opens the
// episode preview for it, never the title search.
function preview(episodeId: string) {
  return {
    data: {
      pendingImportBindingPreview: {
        title: { id: "title-1", name: "Example Show", facet: "ANIME" },
        file: {
          filePath: "/media/anime/Example Show/file.mkv",
          fileName: "file.mkv",
          sizeBytes: 1,
          parsedEpisodes: [],
          parsedAbsoluteNumbers: [],
          suggestedEpisodeIds: [episodeId],
        },
        availableEpisodes: [
          { id: episodeId, seasonNumber: "1", episodeNumber: "1" },
        ],
      },
    },
  };
}

// A file with no title yet: review asks which title it is.
const untitled = (id: string) => ({ ...queueItem(id), titleId: null });

const gone = {
  message: "already decided",
  code: "NOT_FOUND",
  reason: "LIBRARY_PENDING_IMPORT_NOT_FOUND",
};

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
function mountContainer(
  options: {
    review?: boolean;
    user?: typeof fullAccess;
    view?: "anime" | "movies";
  } = {},
) {
  const view = options.view ?? "anime";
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
    mutation(query: string, variables: Record<string, unknown>) {
      return {
        toPromise: () =>
          new Promise((resolve) => {
            mutations.push({ query, variables, resolve });
          }),
      };
    },
  };
  const mutations: Request[] = [];
  // The router hands back the same objects between navigations.
  const searchParams = new URLSearchParams(options.review ? "review=1" : "");
  const setSearchParams = () => {};
  const statusLevels: Array<string | undefined> = [];
  const reviewSnapshots: Array<{
    itemId: string | null;
    position: number;
    isBusy: boolean;
    hasNext: boolean;
    hasPrevious: boolean;
  }> = [];
  const setGlobalStatus = (_message: string, shown?: { level?: string }) => {
    statusLevels.push(shown?.level);
  };
  const user = options.user ?? fullAccess;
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
    "@/lib/hooks/use-auth": { useSessionUser: () => user },
    "@/lib/facets/registry": {
      facetForView: () => ({ id: view === "movies" ? "movie" : "anime" }),
    },
    "@/lib/graphql/mutations": named(),
    "@/lib/graphql/queries": named(),
    "@/lib/graphql/urql-client": {
      isAbortError: () => false,
      makeAbortableFetch: () => undefined,
    },
    "@/lib/graphql/error-message": {
      // The same rule as the real helper: the reason and the code, never
      // the sentence.
      hasGraphQlErrorReason: (error: unknown, reason: string, code: string) =>
        (
          (error as { graphQLErrors?: Array<{ extensions?: object }> } | null)
            ?.graphQLErrors ?? []
        ).some((entry) => {
          const extensions = entry.extensions as
            { reason?: string; code?: string } | undefined;
          return extensions?.reason === reason && extensions.code === code;
        }),
      userFacingGraphQlErrorMessage: (_error: unknown, fallback: string) =>
        fallback,
    },
    "@/lib/types": {
      pendingImportFacetValueForView: () =>
        view === "movies" ? "MOVIE" : "ANIME",
    },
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
  const props = { view, onNavigateBackToOverview: () => {} };

  // One commit: render until no effect or handler has left state to apply.
  const render = (): Element => {
    for (let pass = 0; ; pass += 1) {
      assert.ok(pass < 50, "the container keeps re-rendering");
      dirty = false;
      cursor = 0;
      pendingEffects = [];
      const tree = container(props);
      for (const element of elements(tree)) {
        if (element.type === "PendingImportReview") {
          reviewSnapshots.push({
            itemId: (element.props.item as { id: string } | null)?.id ?? null,
            position: element.props.position as number,
            isBusy: element.props.isBusy as boolean,
            hasNext: element.props.hasNext as boolean,
            hasPrevious: element.props.hasPrevious as boolean,
          });
        }
      }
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
    mutations,
    statusLevels,
    reviewSnapshots,
    libraryRequests: () =>
      requests.filter((request) => request.query === "librariesQuery"),
    previewRequests: () =>
      requests.filter(
        (request) => request.query === "pendingImportBindingPreviewQuery",
      ),
    titleSearches: () =>
      requests.filter(
        (request) => request.query === "pendingImportTitleSearchQuery",
      ),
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

// --- Answers that arrive out of order ---------------------------------------
// The test holds every answer and hands them over in the order it wants; no
// timer decides which one is late.

const twoLibraries = {
  data: {
    libraries: [
      library("library-1", "anime-library"),
      library("library-2", "second-library"),
    ],
  },
};
const review = (tree: Element) =>
  only(tree, (element) => element.type === "PendingImportReview");
const cardIds = (tree: Element) =>
  elements(tree)
    .filter((element) => element.type === "PendingImportCard")
    .map((element) => (element.props.item as { id: string }).id);
const selectLibrary = (tree: Element, id: string) =>
  (
    only(tree, (element) => element.type === "LibraryMultiSelect").props
      .onSelectedLibraryIdsChange as (ids: string[]) => void
  )([id]);
const suggestion = (tree: Element) =>
  (
    review(tree).props.bindingPreview as {
      file: { suggestedEpisodeIds: string[] };
    } | null
  )?.file.suggestedEpisodeIds ?? null;
const reviewedId = (tree: Element) =>
  (review(tree).props.item as { id: string } | null)?.id ?? null;

async function openReview(ids: string[]) {
  const screen = mountContainer({ review: true });
  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(ids));
  await screen.answer(ignored, queuePage([]));
  return screen;
}

test("a late episode preview of the item left behind never reaches the next one", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  let tree = screen.render();
  assert.equal(reviewedId(tree), "a");
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  tree = screen.render();
  assert.equal(reviewedId(tree), "b");
  const [previewA, previewB] = screen.previewRequests();
  assert.equal(previewA.variables.pendingImportId, "a");
  assert.equal(previewB.variables.pendingImportId, "b");

  // A's failure arrives while B still loads: B keeps loading, with no error.
  await screen.answer(previewA, { error: new Error("offline") });
  tree = screen.render();
  assert.equal(review(tree).props.bindingError, null);
  assert.equal(review(tree).props.bindingLoading, true);
  assert.equal(suggestion(tree), null);

  await screen.answer(previewB, preview("episode-of-b"));
  tree = screen.render();
  assert.deepEqual(suggestion(tree), ["episode-of-b"]);
  assert.equal(review(tree).props.bindingLoading, false);
});

test("accepting binds the file on screen to its own suggestion, whatever arrived last", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  (review(screen.render()).props.onSkip as (detail?: number) => void)(1);
  screen.render();
  const [previewA, previewB] = screen.previewRequests();
  // B answers first; A, which the person already left, answers after it.
  await screen.answer(previewB, preview("episode-of-b"));
  await screen.answer(previewA, preview("episode-of-a"));
  const tree = screen.render();
  assert.equal(reviewedId(tree), "b");
  assert.deepEqual(suggestion(tree), ["episode-of-b"]);

  const accept = review(tree).props.onAcceptSuggestion as (id: string) => void;
  // A decision named for another item than the one on screen sends nothing.
  accept("a");
  await settle();
  assert.equal(screen.mutations.length, 0);

  accept("b");
  await settle();
  assert.equal(screen.mutations.length, 1);
  assert.deepEqual(screen.mutations[0].variables, {
    input: { pendingImportId: "b", episodeIds: ["episode-of-b"] },
  });
});

test("the queue of a filter left behind does not come back when its answer is late", async (t) => {
  const screen = mountContainer();
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  let [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["any-library"]));
  await screen.answer(ignored, queuePage([]));
  let tree = screen.render();

  selectLibrary(tree, "library-1");
  tree = screen.render();
  const [firstPending, firstIgnored] = screen.queueReads().slice(2);
  selectLibrary(tree, "library-2");
  screen.render();
  [pending, ignored] = screen.queueReads().slice(4);
  assert.deepEqual(firstPending.variables.libraryIds, ["library-1"]);
  assert.deepEqual(pending.variables.libraryIds, ["library-2"]);

  // The first library answers while the second is still being read: its
  // rows stay out and the page keeps saying it is loading.
  await screen.answer(firstPending, queuePage(["from-library-1"]));
  await screen.answer(firstIgnored, queuePage([]));
  tree = screen.render();
  assert.ok(!cardIds(tree).includes("from-library-1"));
  assert.equal(
    elements(tree).filter((element) => element.type === "LoadingMark").length,
    1,
    "still loading",
  );

  await screen.answer(pending, queuePage(["from-library-2"]));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();
  assert.deepEqual(cardIds(tree), ["from-library-2"]);
  assert.equal(
    elements(tree).filter((element) => element.type === "LoadingMark").length,
    0,
  );
});

test("the review discards a page that arrives after switching libraries while loading", async (t) => {
  const screen = mountContainer({ review: true });
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["first-page"], 51));
  await screen.answer(ignored, queuePage([]));

  let tree = screen.render();
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  tree = screen.render();
  selectLibrary(tree, "library-1");
  screen.render();
  const pendingPages = screen
    .queueReads()
    .slice(2)
    .filter((read) => read.variables.status === "PENDING");
  assert.deepEqual(statuses(pendingPages), ["PENDING@50", "PENDING@0"]);

  await screen.answer(pendingPages[1], queuePage(["first-page"], 51));
  assert.equal(reviewedId(screen.render()), "first-page");
  await screen.answer(pendingPages[0], queuePage(["last-page"], 51));
  tree = screen.render();
  assert.equal(reviewedId(tree), "first-page");
  assert.equal(review(tree).props.position, 1);
  assert.equal(
    screen.queueReads().filter((read) => read.variables.status === "PENDING")
      .length,
    3,
  );
});

test("a decision that ends after the filter changed re-reads with the new filter and leaves the new item alone", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.previewRequests()[0], preview("episode-of-a"));
  let tree = screen.render();
  (review(tree).props.onAcceptSuggestion as (id: string) => void)("a");
  await settle();
  tree = screen.render();
  assert.equal(screen.mutations.length, 1);

  // The bind of A is still out when the person moves to another library.
  selectLibrary(tree, "library-2");
  screen.render();
  const [pending, ignored] = screen.queueReads().slice(2);
  await screen.answer(pending, queuePage(["c"]));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();
  assert.equal(reviewedId(tree), "c");
  const readsBefore = screen.queueReads().length;
  const previewsOfC = () =>
    screen
      .previewRequests()
      .filter((request) => request.variables.pendingImportId === "c");
  assert.equal(previewsOfC().length, 1);
  await screen.answer(previewsOfC()[0], preview("episode-of-c"));
  screen.render();

  await screen.answer(screen.mutations[0], {
    data: { bindPendingImport: { title: { name: "Example Show" } } },
  });
  screen.render();
  const after = screen.queueReads().slice(readsBefore);
  assert.deepEqual(statuses(after), ["PENDING@0", "IGNORED@0"]);
  for (const read of after) {
    assert.deepEqual(read.variables.libraryIds, ["library-2"]);
  }
  await screen.answer(after[0], queuePage(["c"]));
  await screen.answer(after[1], queuePage([]));
  tree = screen.render();

  // C keeps the preview it already had: nothing was wiped and asked again.
  assert.equal(reviewedId(tree), "c");
  assert.deepEqual(suggestion(tree), ["episode-of-c"]);
  assert.equal(previewsOfC().length, 1);
});

test("marking as unknown an item someone else already decided closes the question", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  let tree = screen.render();
  const dialog = (from: Element) =>
    only(from, (element) => element.type === "ConfirmDialog");
  (review(tree).props.onMarkUnknown as (item: unknown) => void)(
    review(tree).props.item,
  );
  tree = screen.render();
  assert.equal(dialog(tree).props.open, true);

  (dialog(tree).props.onConfirm as () => void)();
  await settle();
  screen.render();
  assert.deepEqual(screen.mutations[0].variables, { pendingImportIds: ["a"] });
  await screen.answer(screen.mutations[0], {
    data: {
      ignorePendingImports: { ignored: [], failed: [{ id: "a", ...gone }] },
    },
  });
  // Closed as soon as the answer is in, before the queue is read again.
  assert.equal(dialog(screen.render()).props.open, false);
  const [pending, ignored] = screen.queueReads().slice(2);
  await screen.answer(pending, queuePage(["b"]));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();

  assert.equal(dialog(tree).props.open, false);
  assert.equal(reviewedId(tree), "b");
  assert.equal(screen.statusLevels.at(-1), "WARNING");
  // Nothing is left to send again.
  (dialog(tree).props.onConfirm as () => void)();
  await settle();
  assert.equal(screen.mutations.length, 1);
});

test("a failure that can still be decided stays in the question", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  let tree = screen.render();
  const dialog = (from: Element) =>
    only(from, (element) => element.type === "ConfirmDialog");
  (review(tree).props.onMarkUnknown as (item: unknown) => void)(
    review(tree).props.item,
  );
  tree = screen.render();
  (dialog(tree).props.onConfirm as () => void)();
  await settle();
  screen.render();
  await screen.answer(screen.mutations[0], {
    data: {
      ignorePendingImports: {
        ignored: [],
        failed: [{ id: "a", message: "database is busy" }],
      },
    },
  });
  screen.render();
  const [pending, ignored] = screen.queueReads().slice(2);
  await screen.answer(pending, queuePage(["a", "b"]));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();

  assert.equal(dialog(tree).props.open, true);
  assert.equal(screen.statusLevels.at(-1), "ERROR");
});

test("an ignore failure does not reopen the old library's confirmation", async (t) => {
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  const dialog = (tree: Element) =>
    only(tree, (element) => element.type === "ConfirmDialog");
  let tree = screen.render();
  (review(tree).props.onMarkUnknown as (item: unknown) => void)(
    review(tree).props.item,
  );
  (dialog(screen.render()).props.onConfirm as () => void)();
  await settle();

  selectLibrary(screen.render(), "library-2");
  screen.render();
  const [pending, ignored] = screen.queueReads().slice(2);
  await screen.answer(pending, queuePage(["c"]));
  await screen.answer(ignored, queuePage([]));
  tree = screen.render();
  assert.equal(dialog(tree).props.open, false);
  assert.equal(reviewedId(tree), "c");

  await screen.answer(screen.mutations[0], {
    data: {
      ignorePendingImports: {
        ignored: [],
        failed: [{ id: "a", message: "database is busy" }],
      },
    },
  });
  assert.equal(dialog(screen.render()).props.open, false);
});

test("the second click of a double-click on skip or previous moves nothing", async (t) => {
  const screen = await openReview(["a", "b", "c"]);
  t.after(screen.unmount);

  const press = (name: "onSkip" | "onPrevious", detail?: number) => {
    (review(screen.render()).props[name] as (detail?: number) => void)(detail);
    return reviewedId(screen.render());
  };
  // A double-click is two click events, with click counts 1 and 2. The
  // second one reaches the button when the next item is already up.
  assert.equal(press("onSkip", 1), "b");
  assert.equal(press("onSkip", 2), "b");
  assert.equal(press("onSkip", 1), "c");
  assert.equal(press("onPrevious", 1), "b");
  assert.equal(press("onPrevious", 2), "b");
  // The keyboard sends no click count and keeps moving one item per press.
  assert.equal(press("onPrevious"), "a");
  assert.equal(press("onSkip", 0), "b");
});

test("review does not offer a title match to someone who may not make it", async (t) => {
  const screen = mountContainer({
    review: true,
    user: {
      appPermissions: [],
      libraryPermissions: [grant("library-1", "RESOLVE_IMPORTS")],
    },
  });
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, {
    data: {
      pendingImports: { totalCount: 2, items: [untitled("a"), queueItem("b")] },
    },
  });
  await screen.answer(ignored, queuePage([]));

  // No title search is armed for the item: the query stays empty.
  let tree = screen.render();
  assert.equal(reviewedId(tree), "a");
  assert.equal(review(tree).props.canDecideTitle, false);
  assert.equal(review(tree).props.searchQuery, "");
  assert.equal(screen.titleSearches().length, 0);

  // Binding an episode only takes the permission the queue already asked for.
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  tree = screen.render();
  assert.equal(reviewedId(tree), "b");
  assert.equal(screen.previewRequests().length, 1);
});

test("leaving the review hands the focus back to the button that opened it", async (t) => {
  const focused: string[] = [];
  const host = globalThis as { document?: unknown };
  const previousDocument = host.document;
  host.document = {
    getElementById: (id: string) => ({
      matches: () => true,
      scrollIntoView: () => {},
      focus: () => focused.push(id),
    }),
  };
  t.after(() => {
    host.document = previousDocument;
  });
  const screen = await openReview(["a", "b"]);
  t.after(screen.unmount);

  let tree = screen.render();
  (review(tree).props.onExit as () => void)();
  screen.render();
  assert.deepEqual(focused, ["pending-import-review-start"]);

  // "Show in list" lands on the card of the item instead.
  const start = only(
    screen.render(),
    (element) => element.props.id === "pending-import-review-start",
  );
  (start.props.onClick as () => void)();
  tree = screen.render();
  (review(tree).props.onShowInList as (item: unknown) => void)(
    review(tree).props.item,
  );
  screen.render();
  assert.deepEqual(focused.at(-1), "pending-import-card-a");
});

test("crossing a page boundary in either direction never shows or queries the old page and locks actions while loading", async (t) => {
  const screen = mountContainer({ review: true });
  t.after(screen.unmount);

  const dialog = (from: Element) =>
    only(from, (element) => element.type === "ConfirmDialog");

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [initialPending, initialIgnored] = screen.queueReads();
  await screen.answer(initialPending, queuePage(["p1", "p2"], 52));
  await screen.answer(initialIgnored, queuePage([]));

  let tree = screen.render();
  assert.equal(reviewedId(tree), "p1");
  await screen.answer(screen.previewRequests()[0], preview("ep-p1"));

  // Move to the last item on page 1.
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  tree = screen.render();
  assert.equal(reviewedId(tree), "p2");
  const itemP2 = review(tree).props.item;
  await screen.answer(screen.previewRequests()[1], preview("ep-p2"));
  assert.deepEqual(
    screen.previewRequests().map((req) => req.variables.pendingImportId),
    ["p1", "p2"],
  );

  // Cross forward from page 1 to page 2; hold the page-2 promise open.
  screen.reviewSnapshots.length = 0;
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  tree = screen.render();

  // Not even an intermediate render may show p1 at position 51, nor query p1 again.
  assert.ok(
    screen.reviewSnapshots.every((snapshot) => snapshot.itemId === null),
    `stale item rendered while moving to page 2: ${JSON.stringify(screen.reviewSnapshots)}`,
  );
  assert.deepEqual(
    screen.previewRequests().map((req) => req.variables.pendingImportId),
    ["p1", "p2"],
  );
  assert.equal(reviewedId(tree), null);
  assert.equal(review(tree).props.isBusy, true);
  assert.equal(review(tree).props.hasNext, false);
  assert.equal(review(tree).props.hasPrevious, false);

  // Navigation and decisions stay locked while page 2 is still loading.
  const readsWhileLoadingForward = screen.queueReads().length;
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  (review(tree).props.onPrevious as (detail?: number) => void)(1);
  (review(tree).props.onAcceptSuggestion as (id: string) => void)("p2");
  (review(tree).props.onBind as () => void)();
  (review(tree).props.onResolve as (result: unknown) => void)({
    name: "Example",
    tvdbId: "1",
    imdbId: null,
    slug: null,
    type: null,
    year: 2020,
    status: null,
    overview: null,
    popularity: null,
    posterUrl: null,
    language: null,
    runtimeMinutes: null,
    sortTitle: null,
  });
  (review(tree).props.onMarkUnknown as (item: unknown) => void)(itemP2);
  await settle();
  tree = screen.render();
  assert.equal(screen.queueReads().length, readsWhileLoadingForward);
  assert.equal(screen.mutations.length, 0);
  assert.equal(dialog(tree).props.open, false);

  // Page 2 arrives: opens on p51 (not p52), and only then queries p51's preview.
  const page2Read = screen.queueReads().at(-1)!;
  assert.equal(page2Read.variables.offset, 50);
  await screen.answer(page2Read, queuePage(["p51", "p52"], 52));
  tree = screen.render();
  assert.equal(reviewedId(tree), "p51");
  assert.equal(review(tree).props.position, 51);
  assert.equal(review(tree).props.isBusy, false);
  assert.equal(review(tree).props.hasPrevious, true);
  assert.equal(review(tree).props.hasNext, true);
  const itemP51 = review(tree).props.item;
  assert.deepEqual(
    screen.previewRequests().map((req) => req.variables.pendingImportId),
    ["p1", "p2", "p51"],
  );
  await screen.answer(screen.previewRequests()[2], preview("ep-p51"));

  // Cross backward from page 2 to page 1; hold the page-1 promise open.
  screen.reviewSnapshots.length = 0;
  (review(tree).props.onPrevious as (detail?: number) => void)(1);
  tree = screen.render();

  // Not even an intermediate render may show p52 at position 50, nor query p52.
  assert.ok(
    screen.reviewSnapshots.every((snapshot) => snapshot.itemId === null),
    `stale item rendered while moving back to page 1: ${JSON.stringify(screen.reviewSnapshots)}`,
  );
  assert.deepEqual(
    screen.previewRequests().map((req) => req.variables.pendingImportId),
    ["p1", "p2", "p51"],
  );
  assert.equal(reviewedId(tree), null);
  assert.equal(review(tree).props.isBusy, true);
  assert.equal(review(tree).props.hasNext, false);
  assert.equal(review(tree).props.hasPrevious, false);

  // Navigation and decisions stay locked while page 1 is loading back.
  const readsWhileLoadingBack = screen.queueReads().length;
  (review(tree).props.onSkip as (detail?: number) => void)(1);
  (review(tree).props.onPrevious as (detail?: number) => void)(1);
  (review(tree).props.onAcceptSuggestion as (id: string) => void)("p51");
  (review(tree).props.onBind as () => void)();
  (review(tree).props.onMarkUnknown as (item: unknown) => void)(itemP51);
  await settle();
  tree = screen.render();
  assert.equal(screen.queueReads().length, readsWhileLoadingBack);
  assert.equal(screen.mutations.length, 0);
  assert.equal(dialog(tree).props.open, false);

  // Page 1 arrives: lands on its last item (p2) and queries p2's preview.
  const page1Again = screen.queueReads().at(-1)!;
  assert.equal(page1Again.variables.offset, 0);
  await screen.answer(page1Again, queuePage(["p1", "p2"], 52));
  tree = screen.render();
  assert.equal(reviewedId(tree), "p2");
  assert.equal(review(tree).props.position, 2);
  assert.equal(review(tree).props.isBusy, false);
  assert.deepEqual(
    screen.previewRequests().map((req) => req.variables.pendingImportId),
    ["p1", "p2", "p51", "p2"],
  );
});

test("an empty last review page with a stale count returns to the previous page without reading it twice", async (t) => {
  const screen = mountContainer({ review: true });
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["p50"], 51));
  await screen.answer(ignored, queuePage([]));
  (review(screen.render()).props.onSkip as () => void)();
  screen.render();

  const lastPage = screen.queueReads().at(-1)!;
  assert.equal(lastPage.variables.offset, 50);
  await screen.answer(lastPage, queuePage([], 51));
  const loading = screen.render();
  assert.equal(reviewedId(loading), null);
  assert.equal(review(loading).props.isBusy, true);
  assert.deepEqual(statuses(screen.queueReads()), [
    "PENDING@0",
    "IGNORED@0",
    "PENDING@50",
    "PENDING@0",
  ]);

  await screen.answer(
    screen.queueReads().at(-1)!,
    queuePage(["p49", "p50"], 50),
  );
  const recovered = screen.render();
  assert.equal(reviewedId(recovered), "p50");
  assert.equal(review(recovered).props.isBusy, false);
  assert.equal(screen.queueReads().length, 4);
});

test("an empty first review page with a stale count completes after at most one reread", async (t) => {
  const host = globalThis as { document?: unknown };
  const previousDocument = host.document;
  const focused: string[] = [];
  host.document = {
    getElementById: (id: string) =>
      id === "pending-imports-heading"
        ? { scrollIntoView: () => {}, focus: () => focused.push(id) }
        : null,
  };
  t.after(() => {
    host.document = previousDocument;
  });
  const screen = mountContainer({ review: true });
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(ignored, queuePage(["ignored"]));
  await screen.answer(pending, queuePage([], 1));
  const loading = screen.render();
  assert.equal(reviewedId(loading), null);
  assert.equal(review(loading).props.isBusy, true);
  assert.deepEqual(statuses(screen.queueReads()), [
    "PENDING@0",
    "IGNORED@0",
    "PENDING@0",
  ]);

  await screen.answer(screen.queueReads().at(-1)!, queuePage([], 1));
  const completed = screen.render();
  assert.ok(
    !elements(completed).some(
      (element) => element.type === "PendingImportReview",
    ),
  );
  only(
    completed,
    (element) => element.props.children === "pendingImports.empty",
  );
  assert.equal(screen.queueReads().length, 3);
  assert.deepEqual(focused, ["pending-imports-heading"]);
});

test("matching the last movie on a list page reloads the pending queue", async (t) => {
  const host = globalThis as { window?: unknown };
  const previousWindow = host.window;
  host.window = { setTimeout: () => 1, clearTimeout: () => {} };
  t.after(() => {
    host.window = previousWindow;
  });

  const screen = mountContainer({ view: "movies" });
  t.after(screen.unmount);

  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["first"], 51));
  await screen.answer(ignored, queuePage([]));
  const next = only(
    screen.render(),
    (element) =>
      element.type === "Button" &&
      element.props.children === "pendingImports.next",
  );
  (next.props.onClick as () => void)();
  screen.render();
  const movie = { ...untitled("last"), facet: "MOVIE" };
  await screen.answer(screen.queueReads().at(-1)!, {
    data: { pendingImports: { totalCount: 51, items: [movie] } },
  });
  const card = () =>
    only(screen.render(), (element) => element.type === "PendingImportCard");
  (card().props.onOpenSearch as (item: unknown) => void)(movie);
  (card().props.onResolve as (result: unknown) => void)({
    name: "Movie",
    year: 2026,
    tvdbId: "",
  });
  assert.equal(screen.mutations.length, 1);
  await screen.answer(screen.mutations[0], {
    data: { resolvePendingImport: { title: { id: "movie", name: "Movie" } } },
  });
  const start = only(
    screen.render(),
    (element) => element.props.id === "pending-import-review-start",
  );
  assert.deepEqual(statuses(screen.queueReads().slice(3)), ["PENDING@50"]);
  (start.props.onClick as () => void)();
  assert.equal(review(screen.render()).props.pageLoading, true);

  await screen.answer(screen.queueReads().at(-1)!, queuePage([], 50));
  assert.deepEqual(statuses(screen.queueReads().slice(3)), [
    "PENDING@50",
    "PENDING@0",
  ]);
  await screen.answer(screen.queueReads().at(-1)!, queuePage(["first"], 50));
  assert.equal(reviewedId(screen.render()), "first");
  assert.equal(screen.queueReads().length, 5);
});

async function openReviewDuringRecovery(t: {
  after: (fn: () => void) => void;
}) {
  const screen = mountContainer({ review: true });
  t.after(screen.unmount);
  screen.render();
  await screen.answer(screen.libraryRequests()[0], twoLibraries);
  const [pending, ignored] = screen.queueReads();
  await screen.answer(pending, queuePage(["first"], 101));
  await screen.answer(ignored, queuePage([]));
  for (const [offset, ids] of [
    [50, ["middle"]],
    [100, []],
  ] as const) {
    (review(screen.render()).props.onSkip as () => void)();
    screen.render();
    const request = screen.queueReads().at(-1)!;
    assert.equal(request.variables.offset, offset);
    await screen.answer(request, queuePage([...ids], 101));
  }
  const recovery = screen.queueReads().at(-1)!;
  assert.deepEqual(statuses([recovery]), ["PENDING@50"]);
  return { screen, recovery };
}

for (const [name, answer] of [
  ["network error", { error: new Error("offline") }],
  ["another empty page", queuePage([], 101)],
] as const) {
  test(`a recovery with ${name} shows the error and allows leaving the review`, async (t) => {
    const host = globalThis as { document?: unknown };
    const previousDocument = host.document;
    host.document = { getElementById: () => null };
    t.after(() => {
      host.document = previousDocument;
    });
    const { screen, recovery } = await openReviewDuringRecovery(t);
    await screen.answer(recovery, answer);
    const failed = screen.render();
    only(failed, (element) => element.props.id === "pending-import-load-retry");
    assert.equal(reviewedId(failed), null);
    assert.equal(review(failed).props.pageLoading, false);
    assert.equal(screen.queueReads().length, 5);
    (review(failed).props.onExit as () => void)();
    assert.ok(
      !elements(screen.render()).some(
        (element) => element.type === "PendingImportReview",
      ),
    );
  });
}

test("a late fallback page cannot overwrite the review of a new library", async (t) => {
  const { screen, recovery } = await openReviewDuringRecovery(t);
  selectLibrary(screen.render(), "library-2");
  screen.render();
  const latest = screen
    .queueReads()
    .slice(5)
    .filter((read) => read.variables.status === "PENDING")
    .at(-1)!;
  assert.deepEqual(latest.variables.libraryIds, ["library-2"]);
  assert.equal(latest.variables.offset, 0);
  await screen.answer(latest, queuePage(["new-library"]));
  assert.equal(reviewedId(screen.render()), "new-library");

  const reads = screen.queueReads().length;
  await screen.answer(recovery, queuePage(["old-library"], 101));
  assert.equal(reviewedId(screen.render()), "new-library");
  assert.equal(screen.queueReads().length, reads);
});
