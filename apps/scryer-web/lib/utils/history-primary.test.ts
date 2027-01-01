import assert from "node:assert/strict";
import test from "node:test";

import {
  automaticPrimaryChange,
  primaryUndoBlocks,
} from "./history-primary.ts";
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
      expectedPrimaryFileId: "after",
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

test("only later events for the same file and episode block undo", () => {
  const first = {
    ...event({ episode_ids: ["one"] }),
    id: "first",
    occurredAt: "2027-01-01T01:00:00Z",
  };
  const later = {
    ...event({
      automatic: false,
      manual: true,
      previous_file_ids: ["after"],
      file_id: "new",
      episode_ids: ["one"],
    }),
    id: "later",
    occurredAt: "2027-01-01T02:00:00Z",
  };
  const other = {
    ...later,
    ...event({
      previous_file_ids: ["after"],
      file_id: "new",
      episode_ids: ["two"],
    }),
  };
  assert.equal(
    primaryUndoBlocks([first, later]).get(first.id),
    "error.reason.CATALOG_PRIMARY_UNDO_STALE",
  );
  assert.equal(primaryUndoBlocks([other, first]).size, 0);
  assert.equal(
    primaryUndoBlocks([{ ...later, titleId: "other" }, first]).size,
    0,
  );
  const back = {
    ...event({
      previous_file_ids: ["new"],
      file_id: "after",
      episode_ids: ["one"],
    }),
    id: "back",
    occurredAt: "2027-01-01T03:00:00Z",
  };
  assert.equal(primaryUndoBlocks([back, later, first]).has(first.id), false);
  const gone = {
    ...later,
    eventType: "file_deleted",
    dataJson: JSON.stringify({ data: { file_id: "before" } }),
  };
  assert.equal(
    primaryUndoBlocks([gone, first]).get(first.id),
    "error.reason.CATALOG_PRIMARY_UNDO_FILE_MISSING",
  );
  assert.equal(
    primaryUndoBlocks([
      {
        ...gone,
        eventType: "file_restored",
        id: "restored",
        occurredAt: back.occurredAt,
      },
      gone,
      first,
    ]).size,
    0,
  );
});

test("an upgrade blocks undo by what it did to the replaced file", () => {
  const first = {
    ...event({ episode_ids: ["one"] }),
    id: "first",
    occurredAt: "2027-01-01T01:00:00Z",
  };
  const upgrade = (
    replaced: string,
    updates: string[],
    episodes: string[] = ["one"],
  ) => ({
    ...first,
    id: "upgrade",
    eventType: "file_upgraded",
    occurredAt: "2027-01-01T02:00:00Z",
    dataJson: JSON.stringify({
      data: {
        previous_file_id: replaced,
        current_file_id: "replacement",
        episode_ids: episodes,
        media_updates: updates.map((update_type) => ({
          path: "file.mkv",
          update_type,
        })),
      },
    }),
  });
  const reason = (row: ReturnType<typeof upgrade>) =>
    primaryUndoBlocks([row, first]).get(first.id);
  for (const updates of [["deleted", "created"], ["modified"]]) {
    assert.equal(
      reason(upgrade("before", updates)),
      "error.reason.CATALOG_PRIMARY_UNDO_FILE_MISSING",
    );
  }
  // The library kept the replaced file, so it can still be restored.
  assert.equal(reason(upgrade("before", ["created"])), undefined);
  // The selected file gave its role to the replacement even if it was kept.
  assert.equal(
    reason(upgrade("after", ["created"])),
    "error.reason.CATALOG_PRIMARY_UNDO_STALE",
  );
  assert.equal(reason(upgrade("after", ["created"], ["two"])), undefined);
});
