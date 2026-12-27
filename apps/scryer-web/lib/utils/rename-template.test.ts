import test from "node:test";
import assert from "node:assert/strict";

import {
  applyRenameTemplatePreview,
  previewRenameFileName,
  renameTemplateWritesToken,
  splitRenameTemplateSegments,
  validateFolderTemplateSyntax,
  validateRenameTemplateSyntax,
} from "./rename-template.ts";

const VALID_TOKENS = new Set(["title", "season_order", "edition", "ext"]);
const VALID_FOLDER_TOKENS = new Set(["title", "season"]);
const VALID_MOVIE_FOLDER_TOKENS = new Set([
  "title",
  "year",
  "title_with_article",
  "title_first_character",
  "title_initial",
]);
const SAMPLE_VALUES = {
  title: "The Grey Harbor",
  title_with_article: "Grey Harbor, The",
  title_first_character: "G",
  title_initial: "T",
  edition: "IMAX",
  ext: "mkv",
};

test("validateRenameTemplateSyntax accepts truncate filters", () => {
  assert.equal(
    validateRenameTemplateSyntax(
      "{title|truncate:8|space:_}.{ext}",
      VALID_TOKENS,
    ),
    null,
  );
});

test("validateRenameTemplateSyntax accepts optional groups and rejects unsupported branches", () => {
  const episodeTokens = new Set([
    "title",
    "season_order",
    "episode",
    "absolute_episode",
    "episode_title",
    "quality",
    "ext",
  ]);
  assert.equal(
    validateRenameTemplateSyntax(
      "{title} - S{season_order:2}E{episode:2}{?absolute_episode: ({absolute_episode})}{?episode_title: - {episode_title|truncate:64}} - {quality}.{ext}",
      episodeTokens,
    ),
    null,
  );
  assert.equal(
    validateRenameTemplateSyntax(
      "{?edition:{{literal|else:edition}}}",
      VALID_TOKENS,
    ),
    null,
  );
  assert.deepEqual(
    validateRenameTemplateSyntax(
      "{?title: {?edition: ({edition})}}",
      VALID_TOKENS,
    ),
    { kind: "nestedOptionalGroup" },
  );
  assert.deepEqual(
    validateRenameTemplateSyntax(
      "{?title: {title}|else: fallback}",
      VALID_TOKENS,
    ),
    { kind: "unsupportedOptionalFallback" },
  );
  assert.deepEqual(
    validateRenameTemplateSyntax(
      "{?title|truncate:8: ({title})}",
      VALID_TOKENS,
    ),
    { kind: "invalidOptionalGroup" },
  );
});

test("validateRenameTemplateSyntax rejects invalid truncate filters", () => {
  assert.deepEqual(
    validateRenameTemplateSyntax("{title|truncate:0}", VALID_TOKENS),
    {
      kind: "invalidFilter",
      filter: "truncate:0",
    },
  );
  assert.deepEqual(
    validateRenameTemplateSyntax("{title|truncate:abc}", VALID_TOKENS),
    {
      kind: "invalidFilter",
      filter: "truncate:abc",
    },
  );
});

test("validateFolderTemplateSyntax accepts season padding and escaped braces", () => {
  for (const template of [
    "Season {season}",
    "Season {season:0}",
    "Season {season:2}",
    "{{S{season}}}",
  ]) {
    assert.equal(
      validateFolderTemplateSyntax(template, VALID_FOLDER_TOKENS, "season"),
      null,
    );
  }
  assert.equal(
    applyRenameTemplatePreview("Season {season:2}", VALID_FOLDER_TOKENS, {
      season: "3",
    }),
    "Season 03",
  );
  assert.equal(
    applyRenameTemplatePreview("{{S{season}}}", VALID_FOLDER_TOKENS, {
      season: "3",
    }),
    "{S3}",
  );
});

test("validateFolderTemplateSyntax and preview support optional groups", () => {
  const folderTokens = new Set(["title", "year", "season"]);
  assert.equal(
    validateFolderTemplateSyntax("{title}{?year: ({year})}", folderTokens),
    null,
  );
  assert.equal(
    validateFolderTemplateSyntax(
      "{?season:Season {season}}",
      folderTokens,
      "season",
    ),
    null,
  );
  assert.equal(
    applyRenameTemplatePreview("{title}{?year: ({year})}", folderTokens, {
      title: "Movie",
    }),
    "Movie",
  );
  assert.equal(
    applyRenameTemplatePreview("{title}{?year: ({year})}", folderTokens, {
      title: "Movie",
      year: "2004",
    }),
    "Movie (2004)",
  );
});

test("validateFolderTemplateSyntax rejects malformed or excessive padding", () => {
  for (const [template, padding] of [
    ["Season {season:}", ""],
    ["Season {season:abc}", "abc"],
    ["Season {season:2x}", "2x"],
    ["Season {season:241}", "241"],
    [
      "Season {season:999999999999999999999999999999999999999}",
      "999999999999999999999999999999999999999",
    ],
  ]) {
    assert.deepEqual(
      validateFolderTemplateSyntax(template, VALID_FOLDER_TOKENS, "season"),
      {
        kind: "invalidPadding",
        padding,
      },
    );
  }
});

test("validateFolderTemplateSyntax rejects illegal literal characters", () => {
  for (const character of [
    "<",
    ">",
    ":",
    '"',
    "/",
    "\\",
    "|",
    "?",
    "*",
    "\n",
  ]) {
    assert.deepEqual(
      validateFolderTemplateSyntax(
        `Season${character} {season}`,
        VALID_FOLDER_TOKENS,
        "season",
      ),
      { kind: "illegalCharacter", character },
    );
  }
});

test("validateFolderTemplateSyntax supports safe nested movie folder components", () => {
  const template = "{title_first_character}/{title_with_article} ({year})";
  assert.equal(
    validateFolderTemplateSyntax(
      template,
      VALID_MOVIE_FOLDER_TOKENS,
      undefined,
      true,
    ),
    null,
  );
  assert.equal(
    applyRenameTemplatePreview(template, VALID_MOVIE_FOLDER_TOKENS, {
      ...SAMPLE_VALUES,
      year: "2008",
    }),
    "G/Grey Harbor, The (2008)",
  );

  for (const unsafeTemplate of [
    "/A/{title}",
    "A//{title}",
    "../{title}",
    "A/../{title}",
    "{title}/ /{title}",
    "A/ .. /{title}",
    " . /{title}",
  ]) {
    assert.deepEqual(
      validateFolderTemplateSyntax(
        unsafeTemplate,
        VALID_MOVIE_FOLDER_TOKENS,
        undefined,
        true,
      ),
      { kind: "illegalCharacter", character: "/" },
    );
  }
});

test("the title initial previews the written initial or the shared digit folder", () => {
  const template = "{title_initial}/{title}";
  assert.equal(
    validateFolderTemplateSyntax(
      template,
      VALID_MOVIE_FOLDER_TOKENS,
      undefined,
      true,
    ),
    null,
  );
  assert.equal(
    applyRenameTemplatePreview(
      template,
      VALID_MOVIE_FOLDER_TOKENS,
      SAMPLE_VALUES,
    ),
    "T/The Grey Harbor",
  );
  assert.equal(
    applyRenameTemplatePreview(template, VALID_MOVIE_FOLDER_TOKENS, {
      title: "86 EIGHTY-SIX",
      title_initial: "0-9",
    }),
    "0-9/86 EIGHTY-SIX",
  );
});

test("validateFolderTemplateSyntax requires a title token in the last title folder", () => {
  const tokens = new Set([
    "title",
    "title_with_year",
    "year",
    "title_first_character",
    "title_initial",
    "imdb_id",
    "tvdb_id",
  ]);
  for (const template of [
    "{title_first_character}/{title_with_year}",
    "{year}/{title}",
    "{title_first_character}/[{tvdb_id}]",
    "{title}{?year: ({year})}",
  ]) {
    assert.equal(
      validateFolderTemplateSyntax(template, tokens, undefined, true),
      null,
      template,
    );
  }
  for (const template of [
    "{title_first_character}",
    "{title_initial}",
    "{year}",
    "{title}/Movie",
    "{imdb_id}/x",
    "{title_first_character}/{?imdb_id:{title}}",
  ]) {
    assert.deepEqual(
      validateFolderTemplateSyntax(template, tokens, undefined, true),
      { kind: "missingLeafTitleToken" },
      template,
    );
  }
  // Season and specials folders are single components with no title requirement.
  assert.equal(validateFolderTemplateSyntax("Specials", tokens), null);
});

test("validateRenameTemplateSyntax accepts literal brace escapes", () => {
  assert.equal(
    validateRenameTemplateSyntax("{{edition-{edition}}}", VALID_TOKENS),
    null,
  );
});

test("validateRenameTemplateSyntax rejects unmatched single braces", () => {
  assert.deepEqual(validateRenameTemplateSyntax("prefix {", VALID_TOKENS), {
    kind: "unmatchedOpen",
  });
  assert.deepEqual(validateRenameTemplateSyntax("prefix }", VALID_TOKENS), {
    kind: "unmatchedClose",
  });
});

test("applyRenameTemplatePreview applies truncate before later filters", () => {
  assert.equal(
    applyRenameTemplatePreview(
      "{title|truncate:8|space:_}.{ext}",
      VALID_TOKENS,
      SAMPLE_VALUES,
    ),
    "The_Grey.mkv",
  );
});

test("applyRenameTemplatePreview renders literal brace escapes", () => {
  assert.equal(
    applyRenameTemplatePreview(
      "{{edition-{edition}}}",
      VALID_TOKENS,
      SAMPLE_VALUES,
    ),
    "{edition-IMAX}",
  );
});

test("applyRenameTemplatePreview renders literal brace escapes inside optional groups", () => {
  assert.equal(
    applyRenameTemplatePreview(
      "{?edition:{{cut-{edition}}}}",
      VALID_TOKENS,
      SAMPLE_VALUES,
    ),
    "{cut-IMAX}",
  );
});

test("applyRenameTemplatePreview preserves escaped folder tokens as literals", () => {
  assert.equal(
    applyRenameTemplatePreview(
      "{title} ({{year}})",
      new Set(["title", "year"]),
      { title: "The Grey Harbor", year: "2008" },
    ),
    "The Grey Harbor ({year})",
  );
});

test("applyRenameTemplatePreview renders missing sample values as empty strings", () => {
  assert.equal(
    applyRenameTemplatePreview(
      "{title} - {season_order}.{ext}",
      VALID_TOKENS,
      SAMPLE_VALUES,
    ),
    "The Grey Harbor - .mkv",
  );
});

test("applyRenameTemplatePreview omits missing optional values and truncates present values", () => {
  const episodeTokens = new Set([
    "title",
    "season_order",
    "episode",
    "absolute_episode",
    "episode_title",
    "quality",
    "ext",
  ]);
  const template =
    "{title} - S{season_order:2}E{episode:2}{?absolute_episode: ({absolute_episode})}{?episode_title: - {episode_title|truncate:8}} - {quality}.{ext}";
  assert.equal(
    applyRenameTemplatePreview(template, episodeTokens, {
      title: "The Grey Harbor",
      season_order: "0",
      episode: "4",
      absolute_episode: "",
      episode_title: "Harbor Signal Uprising",
      quality: "2160p",
      ext: "mkv",
    }),
    "The Grey Harbor - S00E04 - Harbor S - 2160p.mkv",
  );
});

test("splitRenameTemplateSegments highlights filtered token specs", () => {
  assert.deepEqual(
    splitRenameTemplateSegments(
      "{title|truncate:8|space:_}.{ext}",
      VALID_TOKENS,
    ),
    [
      { text: "{title|truncate:8|space:_}", isToken: true },
      { text: ".", isToken: false },
      { text: "{ext}", isToken: true },
    ],
  );
});

test("splitRenameTemplateSegments highlights valid optional groups", () => {
  assert.deepEqual(
    splitRenameTemplateSegments(
      "{title}{?edition: ({edition})}.{ext}",
      VALID_TOKENS,
    ),
    [
      { text: "{title}", isToken: true },
      { text: "{?edition: ({edition})}", isToken: true },
      { text: ".", isToken: false },
      { text: "{ext}", isToken: true },
    ],
  );
});

test("splitRenameTemplateSegments leaves escaped literal braces unhighlighted", () => {
  assert.deepEqual(
    splitRenameTemplateSegments(
      "{title} ({{year}})",
      new Set(["title", "year"]),
    ),
    [
      { text: "{title}", isToken: true },
      { text: " ({{year}})", isToken: false },
    ],
  );
});

test("a template writes a token only where it would be rendered", () => {
  assert.equal(renameTemplateWritesToken("{title}.{ext}", "ext"), true);
  assert.equal(renameTemplateWritesToken("{title}.{EXT|space:_}", "ext"), true);
  assert.equal(
    renameTemplateWritesToken("{title}{?edition: {edition}.{ext}}", "ext"),
    true,
  );
  assert.equal(renameTemplateWritesToken("{title} - {quality}", "ext"), false);
  assert.equal(renameTemplateWritesToken("{title}.{{ext}}", "ext"), false);
  assert.equal(renameTemplateWritesToken("{title}{?ext: file}", "ext"), false);
  assert.equal(renameTemplateWritesToken("{title}.{extra}", "ext"), false);
});

const BLOCK_TOKENS = new Set([
  "title",
  "quality_label",
  "bitrate",
  "edition",
  "source_label",
  "audio_label",
  "dual_audio_label",
  "video_codec_label",
  "audio_codec",
  "audio_channels",
  "ext",
]);

test("blocks write separators only between present parts", () => {
  const preview = (template: string, values: Record<string, string>) =>
    applyRenameTemplatePreview(template, BLOCK_TOKENS, values);
  assert.equal(
    preview("{[quality_label, bitrate]}", {
      quality_label: "1080p",
      bitrate: "8.3 Mbps",
    }),
    "[1080p, 8.3 Mbps]",
  );
  assert.equal(
    preview("{(audio_label, source_label, audio_codec audio_channels)}", {
      audio_label: "Dual",
      audio_channels: "2.0",
    }),
    "(Dual, 2.0)",
  );
});

test("dual_audio_label is valid in blocks and optional groups", () => {
  const template =
    "{[dual_audio_label, video_codec_label]}{?dual_audio_label: - {dual_audio_label}}";
  assert.equal(validateRenameTemplateSyntax(template, BLOCK_TOKENS), null);
  for (const [label, expected] of [
    ["", "[x264]"],
    ["Dual", "[Dual, x264] - Dual"],
  ]) {
    assert.equal(
      applyRenameTemplatePreview(template, BLOCK_TOKENS, {
        dual_audio_label: label,
        video_codec_label: "x264",
      }),
      expected,
    );
  }
});

test("empty blocks leave no brackets, double space or dangling dash", () => {
  const template =
    "{title} - {[quality_label]} {[edition]} {[source_label]}.{ext}";
  const preview = (values: Record<string, string>) =>
    applyRenameTemplatePreview(template, BLOCK_TOKENS, {
      title: "Dune",
      ext: "mkv",
      ...values,
    });
  assert.equal(preview({}), "Dune.mkv");
  assert.equal(preview({ edition: "IMAX" }), "Dune - [IMAX].mkv");
  assert.equal(
    preview({ quality_label: "4K", source_label: "Remux" }),
    "Dune - [4K] [Remux].mkv",
  );
});

test("blocks are validated like the server does", () => {
  for (const template of [
    "{title} {[}",
    "{title} {[]}",
    "{title} {[quality_label, ]}",
    "{title} {[, quality_label]}",
    "{title} {[quality_label)}",
    "{title} {[quality_label]",
    "{title} {[quality_label|truncate:2]}",
  ]) {
    assert.ok(
      ["invalidBlock", "unmatchedOpen"].includes(
        validateRenameTemplateSyntax(template, BLOCK_TOKENS)?.kind ?? "",
      ),
      template,
    );
  }
  assert.deepEqual(
    validateRenameTemplateSyntax("{title} {[nope]}", BLOCK_TOKENS),
    { kind: "unknownToken", token: "nope" },
  );
  assert.equal(
    validateFolderTemplateSyntax("{title} {[edition]}", BLOCK_TOKENS)?.kind,
    "invalidBlock",
  );
  assert.ok(renameTemplateWritesToken("{[quality_label, ext]}", "ext"));
});

test("the preview ends a file name the way the server does", () => {
  const tokens = new Set(["title", "edition", "quality_label", "year", "ext"]);
  const sample = {
    title: "Dune",
    quality_label: "4K",
    year: "2021",
    ext: "mkv",
  };
  for (const [template, expected] of [
    ["{title}:{[quality_label]}", "Dune [4K].mkv"],
    ["{title}: {[quality_label]}.{ext}", "Dune [4K].mkv"],
    ["{title}, {[edition]}.{ext}", "Dune.mkv"],
    ["{title} - {[edition]} - {year}.{ext}", "Dune - 2021.mkv"],
    ["{[edition]}, {title}.{ext}", "Dune.mkv"],
    ["{title} \uE002 {year}.{ext}", "Dune \uE002 2021.mkv"],
  ]) {
    assert.equal(
      previewRenameFileName(template, tokens, sample),
      expected,
      template,
    );
  }
});

test("a truncate limit of any size is accepted, as on the server", () => {
  const tokens = new Set(["title", "ext"]);
  for (const limit of ["65536", "18446744073709551616"]) {
    const template = `{title|truncate:${limit}}.{ext}`;
    assert.equal(validateRenameTemplateSyntax(template, tokens), null);
  }
  for (const limit of ["", "0", "-1", "x"]) {
    assert.deepEqual(
      validateRenameTemplateSyntax(`{title|truncate:${limit}}.{ext}`, tokens),
      { kind: "invalidFilter", filter: `truncate:${limit}` },
    );
  }
});
