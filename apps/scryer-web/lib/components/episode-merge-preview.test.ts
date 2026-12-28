import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createElement, type Context } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

import type { Translate } from "@/components/root/types";
import en from "../i18n/locales/en.ts";
import { interpolate } from "../i18n/types.ts";
import { buildEpisodeMergePreview } from "../utils/episode-merge.ts";

test("shows the merge direction, preserves a refused pair and explains why", async () => {
  const server = await createServer({
    root: fileURLToPath(new URL("../..", import.meta.url)),
    server: { middlewareMode: true, ws: false },
    appType: "custom",
    logLevel: "silent",
  });
  try {
    const [view, context] = await Promise.all([
      server.ssrLoadModule("/components/common/episode-merge-preview.tsx"),
      server.ssrLoadModule("/lib/context/translate-context.tsx"),
    ]);
    const Preview =
      view.EpisodeMergePreviewList as typeof import("../../components/common/episode-merge-preview").EpisodeMergePreviewList;
    const translate = context.TranslateContext as Context<Translate | null>;
    const html = renderToStaticMarkup(
      createElement(
        translate.Provider,
        { value: (key, values) => interpolate(en[key] ?? key, values) },
        createElement(Preview, {
          preview: buildEpisodeMergePreview({
            fingerprint: "test",
            totalPairs: 2,
            pairsToMerge: 1,
            pairsRefused: 1,
            refusals: [
              { pairs: 1, reason: "EPISODE_MERGE_SPECIAL" },
              { pairs: 1, reason: "EPISODE_MERGE_NUMBER_REUSED" },
            ],
            totalFileChanges: 0,
            totalRenumbered: 0,
            totalEmptiedSeasons: 0,
            pairs: [
              {
                fromEpisodeId: "d",
                intoEpisodeId: "k",
                fromSeason: "1",
                fromEpisode: "31",
                intoSeason: "2",
                intoEpisode: "5",
                refusal: null,
              },
              {
                fromEpisodeId: "s",
                intoEpisodeId: "e",
                fromSeason: "0",
                fromEpisode: "1",
                intoSeason: "2",
                intoEpisode: "6",
                refusal: "EPISODE_MERGE_SPECIAL",
              },
            ],
            fileChanges: [],
            renumbered: [],
            emptiedSeasons: [],
          }),
        }),
      ),
    );
    assert.match(html, /Before: S01E31.*After: S02E05/);
    assert.match(html, /<li[^>]*>.*S00E01.*S02E06.*Special episode.*<\/li>/);
    assert.doesNotMatch(html, /EPISODE_MERGE_SPECIAL|After: S02E06/);
    // A tag is a short label: the refusal sentence loses its final period.
    assert.match(html, />The old number is already in use</);
  } finally {
    await server.close();
  }
});
