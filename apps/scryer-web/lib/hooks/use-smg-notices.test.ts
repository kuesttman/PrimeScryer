import assert from "node:assert/strict";
import { existsSync, readFileSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import test from "node:test";
import ts from "typescript";
import type * as SmgNotices from "./use-smg-notices.ts";

const require = createRequire(import.meta.url);
const webRoot = path.resolve(import.meta.dirname, "../..");
const SESSION_CACHE_KEY = "scryer.smgNotices.session.v1";

const officialReleaseOffer = {
  available: true,
  currentVersion: "0.12.0",
  latestVersion: "0.16.1",
  latestTag: "v0.16.1",
  releaseUrl: "https://example.test/releases/v0.16.1",
  publishedAt: null,
  checkedAt: "2026-06-15T12:00:00Z",
};

type Slot = {
  value?: unknown;
  current?: unknown;
  deps?: readonly unknown[];
  cleanup?: () => void;
};

// Just enough of React to run one hook: state, refs, memos and effects, with
// a re-render after every state change.
function createHookRuntime() {
  const slots: Slot[] = [];
  let cursor = 0;
  let rendering = false;
  let dirty = false;
  let pendingEffects: Array<() => void> = [];
  let renderHook: () => void = () => {};
  const changed = (previous?: readonly unknown[], next?: readonly unknown[]) =>
    !previous ||
    !next ||
    previous.length !== next.length ||
    previous.some((value, index) => !Object.is(value, next[index]));
  const render = () => {
    if (rendering) {
      dirty = true;
      return;
    }
    rendering = true;
    do {
      dirty = false;
      cursor = 0;
      renderHook();
      const effects = pendingEffects;
      pendingEffects = [];
      for (const effect of effects) effect();
    } while (dirty);
    rendering = false;
  };
  function memo(compute: () => unknown, deps?: readonly unknown[]) {
    const index = cursor++;
    if (!slots[index] || changed(slots[index].deps, deps)) {
      slots[index] = { value: compute(), deps };
    }
    return slots[index].value;
  }
  const react = {
    useState(initial: unknown) {
      const index = cursor++;
      if (!slots[index]) {
        slots[index] = {
          value: typeof initial === "function" ? initial() : initial,
        };
      }
      const slot = slots[index];
      const setState = (next: unknown) => {
        const value =
          typeof next === "function"
            ? (next as (value: unknown) => unknown)(slot.value)
            : next;
        if (Object.is(value, slot.value)) return;
        slot.value = value;
        render();
      };
      return [slot.value, setState];
    },
    useRef(current: unknown) {
      const index = cursor++;
      slots[index] ??= { current };
      return slots[index];
    },
    useMemo: memo,
    useCallback: (callback: unknown, deps?: readonly unknown[]) =>
      memo(() => callback, deps),
    useEffect(effect: () => void | (() => void), deps?: readonly unknown[]) {
      const index = cursor++;
      const previous = slots[index];
      if (previous && !changed(previous.deps, deps)) return;
      const slot: Slot = { deps };
      slots[index] = slot;
      pendingEffects.push(() => {
        previous?.cleanup?.();
        const cleanup = effect();
        slot.cleanup = typeof cleanup === "function" ? cleanup : undefined;
      });
    },
  };
  return {
    react,
    mount(hook: () => void) {
      renderHook = hook;
      render();
    },
  };
}

function storage(entries: Record<string, string> = {}) {
  const values = new Map(Object.entries(entries));
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => void values.set(key, value),
    removeItem: (key: string) => void values.delete(key),
  };
}

// A browser with nothing scheduled on its own: timers and listeners are
// recorded and never fire, so the test decides every step.
function withBrowser(sessionEntries: Record<string, string>) {
  const globals = globalThis as unknown as Record<string, unknown>;
  const saved = { window: globals.window, document: globals.document };
  const ignore = () => {};
  globals.window = {
    sessionStorage: storage(sessionEntries),
    localStorage: storage(),
    addEventListener: ignore,
    removeEventListener: ignore,
    setInterval: () => 1,
    clearInterval: ignore,
    setTimeout: () => 1,
    clearTimeout: ignore,
  };
  globals.document = {
    visibilityState: "visible",
    hidden: false,
    addEventListener: ignore,
    removeEventListener: ignore,
  };
  return () => {
    globals.window = saved.window;
    globals.document = saved.document;
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}

type UpdateAnswer = { data: { smgScryerUpdateNotice: unknown } };

// Load the real hook with its own modules transpiled, and only React, the
// GraphQL client, toasts and scheduling replaced.
function loadSmgNotices(overrides: Record<string, unknown>) {
  const cache = new Map<string, { exports: Record<string, unknown> }>();
  function load(file: string): Record<string, unknown> {
    const cached = cache.get(file);
    if (cached) return cached.exports;
    const module = { exports: {} };
    cache.set(file, module);
    const code = ts.transpileModule(readFileSync(file, "utf8"), {
      compilerOptions: {
        module: ts.ModuleKind.CommonJS,
        target: ts.ScriptTarget.ES2022,
      },
      fileName: file,
    }).outputText;
    const localRequire = (id: string): unknown => {
      if (id in overrides) return overrides[id];
      if (!id.startsWith("@/") && !id.startsWith(".")) return require(id);
      const base = id.startsWith("@/")
        ? path.join(webRoot, id.slice(2))
        : path.resolve(path.dirname(file), id);
      const resolved = [base, base + ".ts", path.join(base, "index.ts")].find(
        (candidate) => existsSync(candidate) && statSync(candidate).isFile(),
      );
      assert.ok(resolved, id);
      return load(resolved);
    };
    new Function("require", "module", "exports", code)(
      localRequire,
      module,
      module.exports,
    );
    return module.exports;
  }
  return load(
    path.join(webRoot, "lib/hooks/use-smg-notices.ts"),
  ) as unknown as typeof SmgNotices;
}

// Mount the hook on a tab whose session cache was written by an older
// version and still holds a release offer, then run the first-paint refresh.
function mountWithLegacyCache() {
  const restoreBrowser = withBrowser({
    [SESSION_CACHE_KEY]: JSON.stringify({
      refreshedAt: Date.now() - 1_000,
      versionCompatibilityNotice: null,
      scryerUpdateNotice: officialReleaseOffer,
    }),
  });
  const updateAnswers: Array<ReturnType<typeof deferred<UpdateAnswer>>> = [];
  const afterFirstPaint: Array<() => void> = [];
  const runtime = createHookRuntime();
  const { useSmgNotices: renderSmgNotices } = loadSmgNotices({
    react: runtime.react,
    "@/components/ui/sonner": { toast: { dismiss() {}, error() {} } },
    "@/lib/graphql/error-message": {
      ERROR_REASON_KEYS: {},
      hasGraphQlErrorReason: () => false,
    },
    "@/lib/graphql/urql-client": {
      backendClient: {
        query: (query: string) => {
          if (query === "smgScryerUpdateNotice") {
            const answer = deferred<UpdateAnswer>();
            updateAnswers.push(answer);
            return { toPromise: () => answer.promise };
          }
          return {
            toPromise: async () => ({
              data: { smgVersionCompatibilityNotice: null },
            }),
          };
        },
      },
    },
    "@/lib/graphql/queries": {
      smgScryerUpdateNoticeQuery: "smgScryerUpdateNotice",
      smgVersionCompatibilityNoticeQuery: "smgVersionCompatibilityNotice",
    },
    "@/lib/hooks/use-settings-subscription": {
      useSettingsSubscription: () => {},
    },
    "@/lib/utils/scheduling": {
      scheduleAfterFirstPaint: (callback: () => void) => {
        afterFirstPaint.push(callback);
        return () => {};
      },
    },
  });
  let notices!: ReturnType<typeof renderSmgNotices>;
  runtime.mount(() => {
    notices = renderSmgNotices({ t: (key: string) => key });
  });
  assert.equal(afterFirstPaint.length, 1);
  afterFirstPaint[0]();
  return { current: () => notices, updateAnswers, restoreBrowser };
}

test("a legacy cached release offer stays hidden while the instance has not answered", async () => {
  const hook = mountWithLegacyCache();
  try {
    // The cache leads the tab to ask the instance once, and its answer is
    // still pending.
    assert.equal(hook.updateAnswers.length, 1);
    assert.equal(hook.current().smgScryerUpdateNotice, null);
    assert.equal(hook.current().showSmgScryerUpdateReminder, false);

    // The instance makes no offer, so none ever appears.
    const answer = hook.updateAnswers[0];
    answer.resolve({ data: { smgScryerUpdateNotice: null } });
    await answer.promise;

    assert.equal(hook.current().smgScryerUpdateNotice, null);
    assert.equal(hook.current().showSmgScryerUpdateReminder, false);
  } finally {
    hook.restoreBrowser();
  }
});

test("a release offer appears only from the instance's own answer", async () => {
  const hook = mountWithLegacyCache();
  try {
    assert.equal(hook.current().showSmgScryerUpdateReminder, false);

    const answer = hook.updateAnswers[0];
    answer.resolve({ data: { smgScryerUpdateNotice: officialReleaseOffer } });
    await answer.promise;

    assert.deepEqual(
      hook.current().smgScryerUpdateNotice,
      officialReleaseOffer,
    );
    assert.equal(hook.current().showSmgScryerUpdateReminder, true);
  } finally {
    hook.restoreBrowser();
  }
});
