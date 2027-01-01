import assert from "node:assert/strict";
import test from "node:test";

import { automaticPrimaryChange } from "./history-primary.ts";
import {
  buildPrimaryFileMutation,
  setPrimaryMovieFileMutation,
  setPrimaryEpisodeFileMutation,
} from "../graphql/mutations.ts";

function event(overrides: Record<string, unknown> = {}) {
  return {
    eventType: "primary_file_changed",
    titleId: "title",
    sourcePath: null,
    destPath: null,
    dataJson: JSON.stringify({
      type: "primary_file_changed",
      data: {
        manual: false,
        automatic: true,
        previous_file_ids: ["before"],
        file_id: "after",
        previous_path: "first.mkv",
        selected_path: "second.mkv",
        episode_ids: [],
        ...overrides,
      },
    }),
  };
}

test("undo restores the previous movie or episode file as a manual choice", () => {
  for (const episodeIds of [[], ["episode"]]) {
    const row = event({ episode_ids: episodeIds });
    const change = automaticPrimaryChange(row);
    assert.equal(change?.previous, "first.mkv");
    assert.equal(change?.selected, "second.mkv");
    assert.ok(change?.undo);
    const result = buildPrimaryFileMutation(row.titleId, change.undo);
    assert.equal(
      result.mutation,
      episodeIds.length
        ? setPrimaryEpisodeFileMutation
        : setPrimaryMovieFileMutation,
    );
    assert.deepEqual(result.variables.input, {
      titleId: "title",
      fileId: "before",
      ...(episodeIds.length ? { episodeId: "episode" } : {}),
    });
  }
});

test("clearing a manual choice and legacy events are not automatic promotions", () => {
  assert.equal(automaticPrimaryChange(event({ automatic: false })), null);
  assert.equal(automaticPrimaryChange(event({ automatic: undefined })), null);
  assert.equal(automaticPrimaryChange(event({ manual: true })), null);
});

test("history never guesses which file or episode to restore", () => {
  for (const data of [
    { previous_file_ids: [] },
    { previous_file_ids: ["a", "b"] },
    { episode_ids: ["one", "two"] },
    { episode_ids: undefined },
    { episode_ids: [""] },
  ]) {
    assert.equal(automaticPrimaryChange(event(data))?.undo, null);
  }
});
