import assert from "node:assert/strict";
import test, { after } from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type ComponentType, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { MemoryRouter } from "react-router";
import { createServer, type ViteDevServer } from "vite";

import type {
  PendingImportBindingPreview,
  PendingImportItem,
} from "../types/pending-imports.ts";

const WEB_ROOT = fileURLToPath(new URL("../..", import.meta.url));

let serverPromise: Promise<ViteDevServer> | null = null;
function viteServer(): Promise<ViteDevServer> {
  serverPromise ??= createServer({
    root: WEB_ROOT,
    server: { middlewareMode: true },
    appType: "custom",
    logLevel: "silent",
  });
  return serverPromise;
}
after(async () => {
  await (await serverPromise)?.close();
});

function pendingItem(overrides: Partial<PendingImportItem>): PendingImportItem {
  return {
    id: "pending-1",
    libraryId: "library-1",
    facet: "ANIME",
    status: "PENDING",
    displayName: "Example Show (2019) [tmdbid-77120]",
    path: "/media/anime/Example Show (2019) [tmdbid-77120]",
    folderPath: "/media/anime/Example Show (2019) [tmdbid-77120]",
    query: "Example Show",
    yearHint: 2019,
    reason: "no_acceptable_metadata_match",
    searchAttempts: [
      {
        query: "Example Show",
        resultCount: 2,
        topResults: ["Example Show (2019)", "Example Show Returns (2021)"],
      },
    ],
    sizeBytes: null,
    createdAt: "2026-01-02T03:04:05Z",
    ...overrides,
  };
}

function candidate(overrides: Record<string, unknown>) {
  return {
    tvdbId: "",
    smgId: null,
    tmdbId: null,
    externalIds: [],
    name: "Example Show",
    imdbId: null,
    slug: null,
    type: "anime",
    year: 2019,
    status: null,
    overview: null,
    popularity: null,
    posterUrl: null,
    language: null,
    runtimeMinutes: null,
    sortTitle: null,
    existingTitleId: null,
    ...overrides,
  };
}

const noop = () => {};

async function renderReview(props: Record<string, unknown>): Promise<string> {
  const server = await viteServer();
  const [
    reviewModule,
    translateModule,
    uiSettingsModule,
    uiSettingsContextModule,
  ] = await Promise.all([
    server.ssrLoadModule("/components/containers/pending-import-review.tsx"),
    server.ssrLoadModule("/lib/context/translate-context.tsx"),
    server.ssrLoadModule("/lib/context/ui-settings-context.tsx"),
    server.ssrLoadModule("/lib/context/ui-settings-react-context.ts"),
  ]);
  const Review = reviewModule.PendingImportReview as ComponentType<
    Record<string, unknown>
  >;
  const TranslateContext = translateModule.TranslateContext as Context<unknown>;
  const UiSettingsContext =
    uiSettingsContextModule.UiSettingsContext as Context<unknown>;
  const defaults = {
    position: 2,
    total: 128,
    hasPrevious: true,
    hasNext: true,
    libraryLabel: "Anime",
    knownTitleHref: null,
    knownTitleLabel: "",
    onPrevious: noop,
    onSkip: noop,
    onExit: noop,
    canDecideTitle: true,
    onMarkUnknown: noop,
    onShowInList: noop,
    onAcceptSuggestion: noop,
    isBusy: false,
    pageLoading: false,
    isResolving: false,
    searchQuery: "Example Show",
    searchYear: "2019",
    searchResults: [],
    searchError: null,
    searching: false,
    onSearchQueryChange: noop,
    onSearchYearChange: noop,
    onResolve: noop,
    bindingLoading: false,
    bindingError: null,
    bindingPreview: null,
    bindingGroups: [],
    expandedBindingSeasonKeys: [],
    selectedEpisodeIds: [],
    formatBindingEpisodeDisplay: () => "",
    onBind: noop,
    onToggleEpisodeSelection: noop,
    onSetSelectedEpisodeIds: noop,
    onSetExpandedBindingSeasonKeys: noop,
  };
  return renderToStaticMarkup(
    createElement(
      MemoryRouter,
      null,
      createElement(
        UiSettingsContext.Provider,
        {
          value: {
            uiSettings: uiSettingsModule.DEFAULT_UI_SETTINGS,
            uiSettingsLoading: false,
            uiSettingsLoaded: true,
            uiSettingsLoadError: null,
            setUiSettings: noop,
            refreshUiSettings: async () => {},
          },
        },
        createElement(
          TranslateContext.Provider,
          { value: (key: string) => key },
          createElement(Review, { ...defaults, ...props }),
        ),
      ),
    ),
  );
}

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

test("an unknown title shows each engine candidate with why it was considered", async () => {
  const html = await renderReview({
    item: pendingItem({}),
    searchResults: [
      candidate({
        tmdbId: 77120,
        externalIds: [{ source: "tmdb", value: "77120" }],
      }),
      candidate({ tmdbId: 91544, name: "Example Show Returns", year: 2021 }),
    ],
  });

  assert.match(html, /data-decision-kind="title"/);
  assert.equal(count(html, 'data-ui="pending-import-search-result"'), 2);
  // The first candidate is the one Enter accepts until the person moves.
  assert.equal(count(html, 'aria-current="true"'), 1);
  assert.equal(count(html, 'data-evidence="PATH_ID"'), 1);
  assert.equal(count(html, 'data-evidence="YEAR_MATCH"'), 1);
  assert.equal(count(html, 'data-evidence="YEAR_DIFFERS"'), 1);
  assert.equal(count(html, 'data-evidence="SCAN_RESULT"'), 2);
  // The dossier lists what the scan searched for.
  assert.match(html, /data-ui="pending-import-review-attempts"/);
  assert.match(html, /id="pending-import-review-unknown-pending-1"/);
  // The highlight is spoken, and the title field has a name of its own.
  assert.match(
    html,
    /data-ui="pending-import-review-candidate-announcement">pendingImports\.review\.candidateAnnouncement</,
  );
  assert.match(
    html,
    /<input[^>]*id="pending-import-search-query-pending-1"[^>]*aria-label="pendingImports\.searchPlaceholder"/,
  );
});

test("a title question says which permission is missing instead of offering the match", async () => {
  const html = await renderReview({
    item: pendingItem({}),
    canDecideTitle: false,
    // Nothing is offered even if candidates were on hand.
    searchResults: [candidate({})],
  });

  assert.match(html, /data-decision-kind="title"/);
  assert.match(html, /data-ui="pending-import-review-permission-missing"/);
  assert.equal(count(html, 'data-ui="pending-import-search-result"'), 0);
  assert.doesNotMatch(html, /pending-import-search-query-/);
  assert.doesNotMatch(html, /candidateAnnouncement/);
  // Setting the item aside takes only the permission the queue asked for.
  assert.match(html, /id="pending-import-review-unknown-pending-1"/);
});

test("an unidentified episode offers the scan suggestion as one action", async () => {
  const preview: PendingImportBindingPreview = {
    title: {
      id: "title-1",
      name: "Example Show",
      facet: "ANIME",
      monitored: true,
    },
    file: {
      filePath: "/media/anime/Example Show/Season 2/Example Show S02E07.mkv",
      fileName: "Example Show S02E07.mkv",
      sizeBytes: 1_500_000_000,
      parsedSeason: 2,
      parsedEpisodes: [7],
      parsedAbsoluteNumbers: [],
      suggestedEpisodeIds: ["episode-19"],
    },
    availableEpisodes: [
      {
        id: "episode-19",
        titleId: "title-1",
        episodeType: "STANDARD",
        episodeNumber: "19",
        seasonNumber: "1",
        monitored: true,
      },
    ],
  };
  const item = pendingItem({
    reason: "episode_lookup_failed",
    titleId: "title-1",
    titleName: "Example Show",
    path: preview.file.filePath,
    searchAttempts: [],
  });

  const suggested = await renderReview({ item, bindingPreview: preview });
  assert.match(suggested, /data-decision-kind="episode"/);
  assert.match(suggested, /id="pending-import-review-accept-pending-1"/);
  // The file's own size fills in when the queue row has none.
  assert.match(suggested, /1\.4 GiB/);

  const unsuggested = await renderReview({
    item,
    bindingPreview: {
      ...preview,
      file: { ...preview.file, suggestedEpisodeIds: [] },
    },
  });
  assert.doesNotMatch(unsuggested, /pending-import-review-accept-/);
  assert.match(unsuggested, /id="pending-import-bind-selected-pending-1"/);
});

test("a folder decision is pointed at the list instead of being decided here", async () => {
  const html = await renderReview({
    item: pendingItem({
      reason: "title_already_owns_another_folder",
      titleId: "title-1",
      titleName: "Example Show",
    }),
    // Candidates left over from the previous item must not be offered.
    searchResults: [candidate({})],
  });

  assert.match(html, /data-decision-kind="other"/);
  assert.match(html, /id="pending-import-review-show-in-list-pending-1"/);
  assert.equal(count(html, 'data-ui="pending-import-search-result"'), 0);
  assert.doesNotMatch(html, /pending-import-review-accept-/);
  assert.doesNotMatch(html, /pending-import-bind-selected-/);
});

test("the review holds its place while the queue page loads", async () => {
  const html = await renderReview({ item: null, pageLoading: true });

  assert.match(html, /data-ui="pending-import-review-loading"/);
  assert.doesNotMatch(html, /data-ui="pending-import-review-dossier"/);
  assert.match(html, /id="pending-import-review-exit"/);
  assert.match(html, /id="pending-import-review-previous"[^>]*disabled=""/);
  assert.match(html, /id="pending-import-review-skip"[^>]*disabled=""/);
});

test("the review keeps its exit without showing loading for an unavailable item", async () => {
  const html = await renderReview({ item: null });

  assert.doesNotMatch(html, /data-ui="pending-import-review-loading"/);
  assert.match(
    html,
    /id="pending-import-review-exit"[^>]*aria-keyshortcuts="Escape"/,
  );
});
