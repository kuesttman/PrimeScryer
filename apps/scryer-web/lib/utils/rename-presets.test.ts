import test from "node:test";
import assert from "node:assert/strict";

import { renameModels } from "./rename-presets.ts";
import {
  applyRenameTemplatePreview,
  validateFolderTemplateSyntax,
  validateRenameTemplateSyntax,
} from "./rename-template.ts";

const SAMPLE: Record<string, string> = {
  title: "Dune",
  title_without_year: "Dune",
  title_with_year: "Dune (2021)",
  year: "2021",
  tmdb_id: "438631",
  quality: "1080p",
  quality_profile: "",
  quality_label: "1080p",
  bitrate: "8.3 Mbps",
  edition: "Extended Cut",
  streaming_service: "AMZN",
  source_label: "WEB-DL",
  dynamic_range_label: "",
  audio_label: "Dual",
  dual_audio_label: "Dual",
  video_codec_label: "x264",
  audio_codec: "EAC3",
  audio_channels: "5.1",
  episode_code: "S01E05",
  season: "1",
  season_order: "1",
  episode: "5",
  absolute_episode: "",
  episode_title: "",
  ext: "mkv",
};
const TOKENS = new Set(Object.keys(SAMPLE));

test("Plex, Kodi and Emby fill valid file and folder templates", () => {
  for (const scope of ["MOVIE", "SERIES", "ANIME"] as const) {
    const models = renameModels(scope);
    for (const server of ["plex", "kodi", "emby"]) {
      const model = models.find(({ id }) => id === server);
      assert.ok(model, server);
      assert.equal(validateRenameTemplateSyntax(model.file, TOKENS), null);
      assert.equal(validateFolderTemplateSyntax(model.folder, TOKENS), null);
      assert.match(
        applyRenameTemplatePreview(model.file, TOKENS, SAMPLE) ?? "",
        scope === "MOVIE" ? /^Dune \(2021\)\.mkv$/ : /^Dune.*S01E05\.mkv$/,
      );
      const extra = { ...SAMPLE, quality_profile: "4K" };
      assert.match(
        applyRenameTemplatePreview(model.file, TOKENS, extra) ?? "",
        / - 4K\.mkv$/,
      );
    }
  }
});

test("the installation defaults render the same names", () => {
  const expected = {
    MOVIE: "Dune (2021) - 1080p.mkv",
    SERIES: "Dune - S01E05 - 1080p.mkv",
    ANIME: "Dune - S01E05 - 1080p.mkv",
  };
  for (const scope of ["MOVIE", "SERIES", "ANIME"] as const) {
    const model = renameModels(scope).find(({ id }) => id === "default");
    assert.ok(model);
    assert.equal(
      applyRenameTemplatePreview(model.file, TOKENS, SAMPLE),
      expected[scope],
    );
  }
});

test("every ready-made model is valid and renders", () => {
  for (const scope of ["MOVIE", "SERIES", "ANIME"] as const) {
    for (const model of renameModels(scope)) {
      assert.equal(validateRenameTemplateSyntax(model.file, TOKENS), null);
      assert.ok(applyRenameTemplatePreview(model.file, TOKENS, SAMPLE));
    }
  }
});

test("the detailed model writes the documented names", () => {
  const [movie] = renameModels("MOVIE");
  assert.equal(
    applyRenameTemplatePreview(movie.file, TOKENS, SAMPLE),
    "Dune (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [Extended Cut] [AMZN.WEB-DL] [Dual, x264, EAC3].mkv",
  );
  const [episode] = renameModels("ANIME");
  assert.equal(
    applyRenameTemplatePreview(episode.file, TOKENS, SAMPLE),
    "Dune (2021) S01E05 - [1080p, 8.3 Mbps] [AMZN.WEB-DL] [Dual, x264, EAC3 5.1].mkv",
  );
});

test("the detailed model tells an added quality profile apart", () => {
  for (const scope of ["MOVIE", "SERIES", "ANIME"] as const) {
    const detailed = renameModels(scope).find(
      (model) => model.id === "detailed",
    );
    assert.match(detailed?.file ?? "", / \{\[quality_profile\]\}\.\{ext\}$/);
  }
});

test("the detailed anime model skips LEG while movies and series keep it", () => {
  const sample = { ...SAMPLE, audio_label: "LEG", dual_audio_label: "" };
  for (const scope of ["MOVIE", "SERIES", "ANIME"] as const) {
    const [model] = renameModels(scope);
    const name = applyRenameTemplatePreview(model.file, TOKENS, sample);
    assert.ok(name);
    const audioPrefix = scope === "ANIME" ? "" : "LEG, ";
    const channels = scope === "MOVIE" ? "" : " 5.1";
    assert.ok(name.endsWith(`[${audioPrefix}x264, EAC3${channels}].mkv`), name);
  }
});
