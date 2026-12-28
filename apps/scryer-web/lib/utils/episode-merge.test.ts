import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import {
  appendEpisodeMergePreview,
  buildEpisodeMergePreview,
  changedEpisodeMergePreviewReason,
  episodeMergeErrorMessage,
  episodeMergeRefusalKey,
  groupEpisodeMergeHistory,
  type EpisodeMergePreviewPage,
  type EpisodeMergeRecord,
} from "./episode-merge.ts";

const page: EpisodeMergePreviewPage = {
  fingerprint: "preview-a",
  totalPairs: 2,
  pairsToMerge: 1,
  pairsRefused: 1,
  refusals: [{ reason: "EPISODE_MERGE_KEPT_APART", pairs: 1 }],
  totalFileChanges: 2,
  totalRenumbered: 1,
  totalEmptiedSeasons: 1,
  pairs: [
    {
      fromEpisodeId: "duplicate",
      intoEpisodeId: "retained",
      fromSeason: "1",
      fromEpisode: "28",
      intoSeason: "2",
      intoEpisode: "3",
      refusal: null,
    },
    {
      fromEpisodeId: "protected",
      intoEpisodeId: "other",
      fromSeason: "1",
      fromEpisode: "29",
      intoSeason: "2",
      intoEpisode: "4",
      refusal: "EPISODE_MERGE_KEPT_APART",
    },
  ],
  fileChanges: [
    {
      fileId: "first",
      filePath: "/library/episode-28.mkv",
      fromEpisodeId: "duplicate",
      intoEpisodeId: "retained",
      roleBefore: "primary",
      roleAfter: "additional",
    },
    {
      fileId: "second",
      filePath: "/library/episode-3.mkv",
      fromEpisodeId: "retained",
      intoEpisodeId: "retained",
      roleBefore: "additional",
      roleAfter: "primary",
    },
  ],
  renumbered: [
    {
      episodeId: "retained",
      fromSeason: "1",
      fromEpisode: "27",
      toSeason: "2",
      toEpisode: "3",
    },
  ],
  emptiedSeasons: [{ collectionId: "season-1", seasonNumber: "1" }],
};

test("projects pair numbers and file links before and after, including a role change on the same row", () => {
  const preview = buildEpisodeMergePreview(page);
  assert.deepEqual(
    preview.pairRows.map(({ before, after, refusal }) => [
      before,
      after,
      refusal,
    ]),
    [
      ["S01E28", "S02E03", null],
      ["S01E29", "S02E04", "EPISODE_MERGE_KEPT_APART"],
    ],
  );
  assert.deepEqual(
    preview.fileRows.map(({ before, after, roleBefore, roleAfter }) => [
      before,
      after,
      roleBefore,
      roleAfter,
    ]),
    [
      ["S01E28", "S02E03", "primary", "additional"],
      ["S01E27", "S02E03", "additional", "primary"],
    ],
  );
  assert.deepEqual(preview.emptiedSeasons, page.emptiedSeasons);
  assert.equal(preview.hasMore, false);
});

test("can load more when only the file list extends past the current page and preserves unknown episode IDs", () => {
  const preview = buildEpisodeMergePreview({
    ...page,
    totalFileChanges: 3,
    fileChanges: [
      { ...page.fileChanges[0], intoEpisodeId: "unloaded" },
      page.fileChanges[1],
    ],
  });
  assert.equal(preview.hasMore, true);
  assert.equal(preview.fileRows[0].after, "unloaded");
});

const record: EpisodeMergeRecord = {
  id: "pair-a",
  runId: "run-a",
  createdAt: "2026-12-28T14:30:00Z",
  fromEpisodeId: "from-a",
  intoEpisodeId: "into-a",
  fromNumbering: {
    seasonNumber: "1",
    episodeNumber: "120",
    absoluteNumber: "120",
  },
  intoNumbering: {
    seasonNumber: "6",
    episodeNumber: "11",
    absoluteNumber: "120",
  },
  origin: "AUTOMATIC",
  undoneAt: "2026-12-28T14:45:00Z",
};

test("groups interleaved history pages by run and exposes undo only for still-merged pairs", () => {
  const active = { ...record, id: "pair-b", undoneAt: null };
  const other = {
    ...record,
    id: "pair-c",
    runId: "run-b",
    origin: "OPERATOR",
  } as const;

  const runs = groupEpisodeMergeHistory([record, other, active, active]);
  assert.deepEqual(
    runs.map(({ runId, pairs, canUndo }) => [
      runId,
      pairs.map(({ id }) => id),
      canUndo,
    ]),
    [
      ["run-a", ["pair-a", "pair-b"], true],
      ["run-b", ["pair-c"], false],
    ],
  );
});

test("keeps episode numbers after undo and falls back for each side independently", () => {
  const [run] = groupEpisodeMergeHistory([
    { ...record, id: "active", undoneAt: null },
    record,
    { ...record, id: "missing", intoNumbering: null },
    {
      ...record,
      id: "absolute",
      fromNumbering: {
        seasonNumber: null,
        episodeNumber: null,
        absoluteNumber: "120",
      },
    },
  ]);
  assert.deepEqual(
    run.pairs.map(({ before, after }) => [before, after]),
    [
      ["S01E120", "S06E11"],
      ["S01E120", "S06E11"],
      ["S01E120", "into-a"],
      ["120", "S06E11"],
    ],
  );
});

test("covers every server refusal and translates by code with a server-message fallback", () => {
  const source = readFileSync(
    new URL(
      "../../../../crates/scryer-application/src/episode_merge_refusal.rs",
      import.meta.url,
    ),
    "utf8",
  );
  const codes = [
    ...source.matchAll(/pub const \w+: &str = "(EPISODE_MERGE_\w+)";/g),
  ];
  assert.ok(codes.length > 0);
  const keys = codes.map(([, code]) => episodeMergeRefusalKey(code));
  assert.ok(keys.every((key) => key?.startsWith("episodeMerge.refusal.")));
  assert.equal(new Set(keys).size, codes.length);
  assert.equal(episodeMergeRefusalKey("constructor"), null);

  const error = (reason: string, code = "VALIDATION_ERROR") => ({
    graphQLErrors: [{ message: "Server detail", extensions: { code, reason } }],
  });
  assert.equal(
    episodeMergeErrorMessage(
      error("EPISODE_MERGE_LINKS_CHANGED"),
      (key) => key,
      "Fallback",
    ),
    "episodeMerge.refusal.linksChanged",
  );
  assert.equal(
    episodeMergeErrorMessage(
      error("EPISODE_MERGE_UNKNOWN"),
      (key) => key,
      "Fallback",
    ),
    "Server detail",
  );
  assert.equal(
    episodeMergeErrorMessage(
      error("EPISODE_MERGE_LINKS_CHANGED", "OTHER"),
      (key) => key,
      "Fallback",
    ),
    "Server detail",
  );
  assert.equal(
    episodeMergeErrorMessage(
      error("", "LOCATION_OPERATION_BUSY"),
      (key) => key,
      "Fallback",
    ),
    "episodeMerge.refusal.titleBusy",
  );
  assert.equal(
    changedEpisodeMergePreviewReason(error("EPISODE_MERGE_PREVIEW_STALE")),
    "EPISODE_MERGE_PREVIEW_STALE",
  );
  assert.equal(
    changedEpisodeMergePreviewReason(error("EPISODE_MERGE_PENDING_DELETION")),
    "EPISODE_MERGE_PENDING_DELETION",
  );
  assert.equal(
    changedEpisodeMergePreviewReason(error("EPISODE_MERGE_TITLE_BUSY")),
    null,
  );
  assert.equal(
    changedEpisodeMergePreviewReason(
      error("EPISODE_MERGE_PREVIEW_STALE", "OTHER"),
    ),
    null,
  );
});

test("appends only pages of the same preview and keeps its original confirmation key", () => {
  const first = { ...page, fileChanges: page.fileChanges.slice(0, 1) };
  const next: EpisodeMergePreviewPage = {
    ...page,
    pairs: [],
    fileChanges: page.fileChanges.slice(1),
    renumbered: [],
    emptiedSeasons: [],
  };
  assert.deepEqual(appendEpisodeMergePreview(first, next), page);
  assert.equal(
    appendEpisodeMergePreview(first, { ...next, fingerprint: "preview-b" }),
    null,
  );
});

test("does not render missing numbering as season or episode zero", () => {
  const preview = buildEpisodeMergePreview({
    ...page,
    pairs: [
      { ...page.pairs[0], fromSeason: "", fromEpisode: "" },
      page.pairs[1],
    ],
  });
  assert.equal(preview.pairRows[0].before, "duplicate");
  assert.equal(preview.pairRows[0].after, "S02E03");
});

test("uses the same episode position for a role-only change with no renumbering", () => {
  const preview = buildEpisodeMergePreview({
    ...page,
    renumbered: [],
    totalRenumbered: 0,
  });
  assert.equal(preview.fileRows[1].before, "S02E03");
  assert.equal(preview.fileRows[1].after, "S02E03");
});
