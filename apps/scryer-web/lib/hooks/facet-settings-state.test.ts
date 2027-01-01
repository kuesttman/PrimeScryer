import assert from "node:assert/strict";
import { readFileSync, existsSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import test from "node:test";
import ts from "typescript";
import type { UseMediaSettingsResult } from "./use-media-settings.ts";
import type { IndexerRoutingHookResult } from "./use-indexer-routing.ts";

const require = createRequire(import.meta.url);
const webRoot = path.resolve(import.meta.dirname, "../..");

// Exercise the real hook callbacks with deterministic state and deferred I/O,
// without needing a browser or timing-dependent React effects.
function harness(client: object) {
  const state: unknown[] = [];
  let cursor = 0;
  const messages: string[] = [];
  const react = {
    ...require("react"),
    useState(initial: unknown) {
      const index = cursor++;
      if (!(index in state))
        state[index] = typeof initial === "function" ? initial() : initial;
      return [
        state[index],
        (next: unknown) => {
          state[index] = typeof next === "function" ? next(state[index]) : next;
        },
      ];
    },
    useCallback: (fn: unknown) => fn,
    useMemo: (fn: () => unknown) => fn(),
    useEffect: () => {},
  };
  const overrides: Record<string, unknown> = {
    react,
    urql: { useClient: () => client },
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
    "@/lib/context/global-status-context": {
      useGlobalStatus: () => (message: string) => messages.push(message),
    },
    "@/lib/hooks/use-settings-subscription": {
      useSettingsSubscription: () => {},
    },
  };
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
    }).outputText;
    const localRequire = (id: string): unknown => {
      if (id in overrides) return overrides[id];
      if (!id.startsWith("@/") && !id.startsWith(".")) return require(id);
      const base = id.startsWith("@/")
        ? path.join(webRoot, id.slice(2))
        : path.resolve(path.dirname(file), id);
      const resolved = [base, base + ".ts", base + ".tsx"].find(existsSync);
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
  return {
    messages,
    render<T>(file: string, name: string, scope = "ANIME"): T {
      cursor = 0;
      const hook = load(path.join(webRoot, "lib/hooks", file))[name] as (
        args: object,
      ) => T;
      return hook({
        activeQualityScopeId: scope,
        view: scope === "MOVIE" ? "movies" : scope.toLowerCase(),
      });
    },
    load,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

test(
  "media-only mutation hydration preserves loaded quality profiles and personas",
  { timeout: 10_000 },
  async () => {
    const quality = {
      profiles: [
        {
          id: "custom",
          name: "Custom",
          criteria: {
            qualityTiers: ["1080P"],
            sourceAllowlist: [],
            sourceBlocklist: [],
            videoCodecAllowlist: [],
            videoCodecBlocklist: [],
            audioCodecAllowlist: [],
            audioCodecBlocklist: [],
          },
        },
      ],
      globalProfileId: "custom",
      globalScoringPersona: "QUALITY",
      categorySelections: [{ scope: "ANIME", overrideProfileId: "custom" }],
      categoryPersonaSelections: [
        {
          scope: "ANIME",
          overridePersona: "QUALITY",
          effectivePersona: "QUALITY",
          inheritsGlobal: false,
        },
      ],
    };
    const media = {
      scope: "ANIME",
      libraryPath: "",
      rootFolders: [],
      requiredAudioLanguages: [],
    };
    const h = harness({
      query: () => ({
        toPromise: async () => ({
          data: { qualityProfileSettings: quality, mediaSettings: media },
        }),
      }),
      mutation: () => ({
        toPromise: async () => ({
          data: {
            updateMediaSettings: { ...media, requiredAudioLanguages: ["jpn"] },
          },
        }),
      }),
    });
    const render = () =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
      );
    await render().refreshMediaSettings();
    const before = render();
    assert.equal(before.globalQualityProfileId, "custom");
    await before.saveCategoryRequiredAudioLanguages(["jpn"]);
    const after = render();
    assert.strictEqual(after.qualityProfiles, before.qualityProfiles);
    assert.strictEqual(
      after.categoryQualityProfileOverrides,
      before.categoryQualityProfileOverrides,
    );
    assert.strictEqual(
      after.categoryPersonaSelections,
      before.categoryPersonaSelections,
    );
    assert.equal(after.globalScoringPersona, before.globalScoringPersona);
    assert.deepEqual(after.categoryRequiredAudioLanguages.ANIME, ["jpn"]);
  },
);

test(
  "audio language preference saves send only the change and adopt the saved facet",
  { timeout: 10_000 },
  async () => {
    const inputs: object[] = [];
    const media = {
      scope: "ANIME",
      libraryPath: "",
      rootFolders: [],
      requiredAudioLanguages: [],
      preferredAudioLanguages: ["deu", "jpn"],
      optionalAudioLanguages: [],
      optionalAudioLanguagesKeepSearching: false,
    };
    const h = harness({
      mutation: (_query: string, variables: { input: object }) => {
        inputs.push(variables.input);
        return {
          toPromise: async () => ({ data: { updateMediaSettings: media } }),
        };
      },
    });
    const render = () =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
      );
    const scope = "ANIME";
    await render().saveCategoryAudioLanguagePreferences({
      preferredAudioLanguages: ["deu", "jpn"],
    });
    assert.deepEqual(inputs, [
      { scope, preferredAudioLanguages: ["deu", "jpn"] },
    ]);
    assert.deepEqual(render().categoryAudioLanguagePreferences.ANIME, {
      preferredAudioLanguages: ["deu", "jpn"],
      optionalAudioLanguages: [],
      optionalAudioLanguagesKeepSearching: false,
    });
    assert.equal(render().mediaSettingsSaving, false);
  },
);

test(
  "a failed audio language preference save restores the previous preferences",
  { timeout: 10_000 },
  async () => {
    const response = deferred<{ error: Error }>();
    const h = harness({
      mutation: () => ({ toPromise: () => response.promise }),
    });
    const render = () =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
      );
    const scope = "ANIME";
    const before = render().categoryAudioLanguagePreferences[scope];
    const saving = render().saveCategoryAudioLanguagePreferences({
      optionalAudioLanguagesKeepSearching: true,
    }) as Promise<void>;
    assert.equal(
      render().categoryAudioLanguagePreferences[scope]
        .optionalAudioLanguagesKeepSearching,
      true,
    );
    assert.equal(render().mediaSettingsSaving, true);
    response.resolve({ error: new Error("save rejected") });
    await assert.rejects(saving, /save rejected/);
    assert.deepEqual(render().categoryAudioLanguagePreferences[scope], before);
    assert.equal(render().mediaSettingsSaving, false);
    assert.deepEqual(h.messages, ["save rejected"]);
  },
);

test(
  "failed general save restores the previous value and releases the save lock",
  { timeout: 10_000 },
  async () => {
    const response = deferred<{ error: Error }>();
    const h = harness({
      mutation: () => ({ toPromise: () => response.promise }),
    });
    const render = () =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
      );
    const before = render();
    before.setCategoryMonitorSpecials((previous) => ({
      ...previous,
      ANIME: "true",
    }));
    const saving = before.saveSetting(
      "system",
      "ANIME",
      "anime.monitor_specials",
      "true",
    );
    assert.equal(render().mediaSettingsSaving, true);
    response.resolve({ error: new Error("save rejected") });
    await saving;
    const after = render();
    assert.equal(after.categoryMonitorSpecials.ANIME, "false");
    assert.equal(after.mediaSettingsSaving, false);
    assert.deepEqual(h.messages, ["save rejected"]);
  },
);

test(
  "indexer edits do not overlap and stale reads cannot replace saved routing",
  { timeout: 10_000 },
  async () => {
    const read = deferred<object>();
    const save = deferred<object>();
    let writes = 0;
    const h = harness({
      query: () => ({ toPromise: () => read.promise }),
      mutation: () => {
        writes++;
        return { toPromise: () => save.promise };
      },
    });
    const render = () =>
      h.render<IndexerRoutingHookResult>(
        "use-indexer-routing.ts",
        "useIndexerRouting",
      );
    render().hydrateIndexerRouting(
      [{ id: "indexer" } as never],
      [
        {
          indexerId: "indexer",
          enabled: true,
          categories: ["5070"],
          priority: 1,
        },
      ],
    );
    const pendingRead = render().refreshIndexerRouting();
    const pendingSave = render().updateIndexerRoutingForScope("indexer", {
      categories: ["5000"],
    });
    await render().updateIndexerRoutingForScope("indexer", {
      categories: ["2000"],
    });
    assert.equal(writes, 1);
    save.resolve({
      data: {
        updateIndexerRouting: [
          {
            indexerId: "indexer",
            enabled: true,
            categories: ["5000"],
            priority: 1,
          },
        ],
      },
    });
    await pendingSave;
    read.resolve({
      data: {
        indexers: [{ id: "indexer" }],
        indexerRouting: [
          {
            indexerId: "indexer",
            enabled: true,
            categories: ["5070"],
            priority: 1,
          },
        ],
      },
    });
    await pendingRead;
    assert.deepEqual(render().activeScopeRouting.indexer.categories, ["5000"]);
  },
);

test("download-client state retains server order and appends newly configured clients", () => {
  const h = harness({});
  const { buildDownloadClientRoutingState } = h.load(
    path.join(webRoot, "lib/utils/download-client-routing.ts"),
  );
  const build = buildDownloadClientRoutingState as (
    clients: object[],
    entries: object[],
  ) => { order: string[] };
  assert.deepEqual(
    build(
      [{ id: "a" }, { id: "b" }, { id: "new" }],
      [{ clientId: "b" }, { clientId: "removed" }, { clientId: "a" }],
    ).order,
    ["b", "a", "new"],
  );
});

test(
  "a category quality profile save sends every field the mutation input requires",
  { timeout: 10_000 },
  async () => {
    const criteria = {
      qualityTiers: ["1080P"],
      sourceAllowlist: [],
      sourceBlocklist: [],
      videoCodecAllowlist: [],
      videoCodecBlocklist: [],
      audioCodecAllowlist: [],
      audioCodecBlocklist: [],
    };
    const quality = {
      profiles: [
        { id: "custom", name: "Custom", criteria },
        { id: "compact", name: "Compact", criteria },
      ],
      globalProfileId: "custom",
      globalScoringPersona: "QUALITY",
      categorySelections: [],
      categoryPersonaSelections: [],
    };
    const media = {
      scope: "ANIME",
      libraryPath: "",
      rootFolders: [],
      requiredAudioLanguages: [],
    };
    const inputs: object[] = [];
    const h = harness({
      query: () => ({
        toPromise: async () => ({
          data: { qualityProfileSettings: quality, mediaSettings: media },
        }),
      }),
      mutation: (_query: string, variables: { input: object }) => {
        inputs.push(variables.input);
        return {
          toPromise: async () => ({
            data: { saveQualityProfileSettings: quality },
          }),
        };
      },
    });
    const render = () =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
      );
    await render().refreshMediaSettings();
    await render().saveCategoryQualityProfileOverride("compact");
    assert.deepEqual(inputs, [
      {
        profiles: [],
        globalProfileId: null,
        categorySelections: [
          { scope: "ANIME", profileId: "compact", inheritGlobal: false },
        ],
        categoryPersonaSelections: [],
        replaceExisting: false,
      },
    ]);
  },
);

test(
  "movie category placement saves explicitly and reopens with the saved value",
  { timeout: 10_000 },
  async () => {
    let saved = false;
    const media = () => ({
      scope: "MOVIE",
      libraryPath: "",
      rootFolders: [],
      requiredAudioLanguages: [],
      keepMovieCategory: saved,
    });
    const inputs: Array<{ keepMovieCategory?: boolean }> = [];
    const client = {
      query: (query: string) => ({
        toPromise: async () => {
          assert.match(query, /\bkeepMovieCategory\b/);
          return { data: { mediaSettings: media() } };
        },
      }),
      mutation: (
        query: string,
        { input }: { input: (typeof inputs)[number] },
      ) => ({
        toPromise: async () => {
          assert.match(query, /\bkeepMovieCategory\b/);
          inputs.push(input);
          saved = input.keepMovieCategory ?? saved;
          return { data: { updateMediaSettings: media() } };
        },
      }),
    };
    const open = () => {
      const h = harness(client);
      return () =>
        h.render<UseMediaSettingsResult>(
          "use-media-settings.ts",
          "useMediaSettings",
          "MOVIE",
        );
    };
    const submit = { preventDefault() {} } as React.FormEvent<HTMLFormElement>;
    const render = open();
    await render().refreshMediaSettings();
    await render().updateCategoryMediaProfileSettings(submit);
    assert.equal(inputs.at(-1)?.keepMovieCategory, undefined);

    render().setKeepMovieCategory(true);
    await render().updateCategoryMediaProfileSettings(submit);
    assert.equal(inputs.at(-1)?.keepMovieCategory, true);
    const reopened = open();
    await reopened().refreshMediaSettings();
    assert.equal(reopened().keepMovieCategory, true);
    reopened().setKeepMovieCategory(false);
    await reopened().updateCategoryMediaProfileSettings(submit);
    assert.equal(inputs.at(-1)?.keepMovieCategory, false);
    assert.equal(reopened().keepMovieCategory, false);
  },
);

test(
  "colon replacement saves per facet and reopens with the saved value",
  { timeout: 20_000 },
  async () => {
    const saved = new Map<string, string>();
    const media = (scope: string) => ({
      scope,
      libraryPath: "",
      rootFolders: [],
      requiredAudioLanguages: [],
      colonReplacement: saved.get(scope) ?? "REMOVE",
    });
    const client = {
      query: (query: string, { scope }: { scope: string }) => ({
        toPromise: async () => {
          assert.match(query, /\bcolonReplacement\b/);
          return { data: { mediaSettings: media(scope) } };
        },
      }),
      mutation: (
        query: string,
        { input }: { input: { scope: string; colonReplacement?: string } },
      ) => ({
        toPromise: async () => {
          assert.match(query, /\bcolonReplacement\b/);
          if (input.colonReplacement)
            saved.set(input.scope, input.colonReplacement);
          return { data: { updateMediaSettings: media(input.scope) } };
        },
      }),
    };
    const open = (scope: string) => {
      const h = harness(client);
      return () =>
        h.render<UseMediaSettingsResult>(
          "use-media-settings.ts",
          "useMediaSettings",
          scope,
        );
    };
    const submit = { preventDefault() {} } as React.FormEvent<HTMLFormElement>;
    const movie = open("MOVIE");
    await movie().refreshMediaSettings();
    assert.equal(movie().colonReplacement, "REMOVE");
    movie().setColonReplacement("SMART_DASH");
    await movie().updateCategoryMediaProfileSettings(submit);
    const anime = open("ANIME");
    await anime().refreshMediaSettings();
    assert.equal(anime().colonReplacement, "REMOVE");
    anime().setColonReplacement("DASH");
    await anime().updateCategoryMediaProfileSettings(submit);
    const reopened = open("MOVIE");
    await reopened().refreshMediaSettings();
    assert.equal(reopened().colonReplacement, "SMART_DASH");
    assert.equal(saved.get("ANIME"), "DASH");
  },
);

test(
  "automatic primary is one switch across media scopes and a rejected save keeps the last value",
  { timeout: 30_000 },
  async () => {
    const inputs: object[] = [];
    const h = harness({
      query: () => ({
        toPromise: async () => ({
          data: {
            mediaSettings: {
              scope: "ANIME",
              automaticPrimary: true,
              libraryPath: "",
              rootFolders: [],
              requiredAudioLanguages: [],
            },
          },
        }),
      }),
      mutation: (_query: string, { input }: { input: object }) => ({
        toPromise: async () => {
          inputs.push(input);
          return inputs.length === 1
            ? { data: { updateMediaSettings: { automaticPrimary: false } } }
            : { error: new Error("save rejected") };
        },
      }),
    });
    const render = (scope: string) =>
      h.render<UseMediaSettingsResult>(
        "use-media-settings.ts",
        "useMediaSettings",
        scope,
      );
    await render("ANIME").refreshMediaSettings();
    assert.equal(render("ANIME").automaticPrimary, true);
    const key = "media.automatic_primary";
    await render("ANIME").saveSetting("system", undefined, key, "false");
    assert.equal(render("MOVIE").automaticPrimary, false);
    await render("MOVIE").saveSetting("system", undefined, key, "true");
    assert.equal(render("ANIME").automaticPrimary, false);
    assert.deepEqual(inputs, [
      { scope: "ANIME", automaticPrimary: false },
      { scope: "MOVIE", automaticPrimary: true },
    ]);
    assert.deepEqual(h.messages, ["save rejected"]);
  },
);
