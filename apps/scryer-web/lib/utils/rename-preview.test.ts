import assert from "node:assert/strict";
import test from "node:test";

import { decisionTagForCode } from "./decision-tags.ts";
import {
  compareRenamePaths,
  filterRenamePreview,
  sumRenameSituationCounts,
} from "./rename-preview.ts";

test("rename and audio codes map to translations, tones and symbols", () => {
  assert.deepEqual(decisionTagForCode("COLLISION"), {
    key: "rename.tag.collision",
    tone: "warning",
    symbol: "alert",
  });
  assert.deepEqual(decisionTagForCode("DUAL"), {
    key: "rename.tag.dual",
    tone: "positive",
    symbol: "audio",
  });
  for (const code of [
    "BLOCKED",
    "RENAME_ONLY",
    "MOVE_FOLDER",
    "MOVE_AND_RENAME",
    "COMPANION",
    "UNCHANGED",
    "MULTI",
    "LEG",
    "PORTUGUESE_AUDIO",
    "UNPROVEN",
  ]) {
    assert.match(decisionTagForCode(code).key ?? "", /^rename\.tag\./, code);
  }
});

test("unrecognized codes leave the label to the caller and use a neutral symbol", () => {
  for (const code of ["NEW_SITUATION", "constructor", "__proto__"]) {
    assert.deepEqual(decisionTagForCode(code), {
      key: null,
      tone: "neutral",
      symbol: "question",
    });
  }
});

test("filtering uses the situation code and prioritizes issues across titles", () => {
  const items = [
    { situation: "MOVE_FOLDER", title: "Forest" },
    { situation: "BLOCKED", title: "Forest" },
    { situation: "MOVE_FOLDER", title: "River" },
    { situation: "COLLISION", title: "River" },
    { situation: "FUTURE_CODE", title: "River" },
  ];
  assert.deepEqual(filterRenamePreview(items, null), [
    items[3],
    items[1],
    items[0],
    items[2],
    items[4],
  ]);
  assert.deepEqual(filterRenamePreview(items, "MOVE_FOLDER"), [
    items[0],
    items[2],
  ]);
  assert.deepEqual(filterRenamePreview(items, "FUTURE_CODE"), [items[4]]);
  assert.deepEqual(filterRenamePreview(items, "UNCHANGED"), []);
});

test("bulk counts add across plans independently of the item sample", () => {
  assert.deepEqual(
    sumRenameSituationCounts([
      { situation: "UNCHANGED", count: 35 },
      { situation: "BLOCKED", count: 4 },
      { situation: "UNCHANGED", count: 21 },
    ]),
    [
      { situation: "BLOCKED", count: 4 },
      { situation: "UNCHANGED", count: 56 },
    ],
  );
});

test("path comparison keeps unchanged directory, filename and extension text unmarked", () => {
  const move = compareRenamePaths("/media/Old/Film.mkv", "/media/New/Film.mkv");
  assert.deepEqual(move.current, [
    { prefix: "/media/", change: "Old", suffix: "/" },
    { prefix: "Film.mkv", change: "", suffix: "" },
  ]);
  const rename = compareRenamePaths(
    "Library\\Film.mkv",
    "Library\\Film 🎬.mkv",
  );
  assert.deepEqual(rename.proposed, [
    { prefix: "Library\\", change: "", suffix: "" },
    { prefix: "Film", change: " 🎬", suffix: ".mkv" },
  ]);
});

test("path comparison marks the whole word when the change is inside it", () => {
  const { current, proposed } = compareRenamePaths(
    "Show/Arquivo S01E02.mkv",
    "Show/A Cidade S01E12.mkv",
  );
  assert.deepEqual(current[1], {
    prefix: "",
    change: "Arquivo S01E02",
    suffix: ".mkv",
  });
  assert.deepEqual(proposed[1], {
    prefix: "",
    change: "A Cidade S01E12",
    suffix: ".mkv",
  });
});
