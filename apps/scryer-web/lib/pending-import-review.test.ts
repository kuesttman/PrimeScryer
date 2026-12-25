import assert from "node:assert/strict";
import test from "node:test";
import {
  candidateEvidence,
  clampReviewIndex,
  describePendingImportDecision,
  externalIdsInPath,
  isRepeatedClick,
  nextReviewCursor,
  pendingImportReasonLabel,
  previousReviewCursor,
  reviewKeyAction,
  reviewPosition,
  splitPendingImportPath,
} from "./pending-import-review.ts";

const idle = {
  typing: false,
  onControl: false,
  overlayOpen: false,
  busy: false,
};

test("an item without a title asks which title it is", () => {
  const decision = describePendingImportDecision({
    facet: "SERIES",
    reason: "no_metadata_search_results",
    titleId: null,
  });
  assert.equal(decision.kind, "title");
  assert.equal(decision.canSearchOrBind, true);
});

test("an episodic item with a title asks which episode it is", () => {
  for (const facet of ["SERIES", "ANIME"]) {
    assert.equal(
      describePendingImportDecision({
        facet,
        reason: "episode_lookup_failed",
        titleId: "title-1",
      }).kind,
      "episode",
    );
  }
});

test("a movie conflict can be matched again, other ownership reasons cannot", () => {
  const movieConflict = describePendingImportDecision({
    facet: "MOVIE",
    reason: "title_already_owns_another_folder",
    titleId: "title-1",
  });
  assert.equal(movieConflict.kind, "title");
  assert.equal(movieConflict.canFixMatch, true);
  assert.equal(movieConflict.ownershipConflict, true);
  assert.equal(movieConflict.canSearchOrBind, false);

  for (const reason of [
    "title_already_owns_another_folder",
    "folder_ownership_changed_by_user",
    "invalid_title_folder_ownership",
  ]) {
    assert.equal(
      describePendingImportDecision({
        facet: "SERIES",
        reason,
        titleId: "title-1",
      }).kind,
      "other",
    );
  }
});

test("a layout choice and a bound movie are not identity questions", () => {
  const layout = describePendingImportDecision({
    facet: "ANIME",
    reason: "library_layout_choice_required",
    titleId: "title-1",
  });
  assert.equal(layout.kind, "other");
  assert.equal(layout.layoutChoice, true);

  assert.equal(
    describePendingImportDecision({
      facet: "MOVIE",
      reason: "skipped_file_metadata_unreadable",
      titleId: "title-1",
    }).kind,
    "other",
  );
  // Without a title there is nothing to choose a layout for.
  assert.equal(
    describePendingImportDecision({
      facet: "ANIME",
      reason: "library_layout_choice_required",
      titleId: null,
    }).kind,
    "title",
  );
});

test("a reason without a sentence shows its code", () => {
  const t = (key: string) =>
    key === "pendingImports.reason.episode_lookup_failed"
      ? "Episode not identified"
      : key;
  assert.equal(
    pendingImportReasonLabel("episode_lookup_failed", t),
    "Episode not identified",
  );
  assert.equal(
    pendingImportReasonLabel("some_future_scanner_code", t),
    "some_future_scanner_code",
  );
});

test("a path splits into its folder and its last segment", () => {
  assert.deepEqual(splitPendingImportPath("/media/Shows/Example/S01E02.mkv"), {
    folder: "/media/Shows/Example/",
    name: "S01E02.mkv",
  });
  assert.deepEqual(splitPendingImportPath("/media/Shows/Example/"), {
    folder: "/media/Shows/",
    name: "Example",
  });
  assert.deepEqual(splitPendingImportPath("C:\\Media\\Example"), {
    folder: "C:\\Media\\",
    name: "Example",
  });
  assert.deepEqual(splitPendingImportPath("Example"), {
    folder: "",
    name: "Example",
  });
});

test("external id tags are read from a path once each", () => {
  assert.deepEqual(
    externalIdsInPath(
      "/media/Shows/Example (2019) [tmdbid-86807]/Season 1/Example {tvdb-4321} [TMDBID-86807].mkv",
    ),
    [
      { source: "tmdb", value: "86807" },
      { source: "tvdb", value: "4321" },
    ],
  );
  assert.deepEqual(
    externalIdsInPath("/media/Movies/Example {imdb-tt0123456}"),
    [{ source: "imdb", value: "tt0123456" }],
  );
  assert.deepEqual(
    externalIdsInPath("/media/Movies/Example (2019) [1080p]"),
    [],
  );
  // A bare number or an untagged word is not an id.
  assert.deepEqual(externalIdsInPath("/media/tmdb/86807/Example"), []);
});

test("candidate evidence lists the facts that bear on it, strongest first", () => {
  const item = {
    path: "/media/Shows/Example (2019) [tmdbid-86807]",
    yearHint: 2019,
    searchAttempts: [
      { topResults: ["Example (2019)", "Another Example (2021)"] },
    ],
  };
  assert.deepEqual(
    candidateEvidence(item, {
      name: "Example",
      year: 2019,
      tmdbId: 86807,
      tvdbId: "",
    }),
    [
      { kind: "PATH_ID", source: "tmdb", value: "86807" },
      { kind: "YEAR_MATCH", year: 2019 },
      { kind: "SCAN_RESULT" },
    ],
  );
  assert.deepEqual(
    candidateEvidence(item, {
      name: "Another Example",
      year: 2021,
      tmdbId: 5,
      externalIds: [{ source: "TVDB", value: "86807" }],
    }),
    [
      { kind: "YEAR_DIFFERS", candidateYear: 2021, fileYear: 2019 },
      { kind: "SCAN_RESULT" },
    ],
  );
});

test("candidate evidence says nothing it cannot support", () => {
  assert.deepEqual(
    candidateEvidence(
      { path: "/media/Shows/Example", yearHint: null, searchAttempts: [] },
      { name: "Example", year: 2019, tmdbId: 86807 },
    ),
    [],
  );
  // A candidate without a year neither matches nor differs.
  assert.deepEqual(
    candidateEvidence(
      {
        path: "/media/Shows/Example",
        yearHint: 2019,
        searchAttempts: [{ topResults: ["Example"] }],
      },
      { name: "Example", year: null },
    ),
    [{ kind: "SCAN_RESULT" }],
  );
});

test("the cursor walks the queue page by page and stops at both ends", () => {
  const page = { pageSize: 50, itemCount: 50, totalCount: 120 };
  assert.equal(reviewPosition({ offset: 50, index: 2 }), 53);
  assert.deepEqual(nextReviewCursor({ offset: 0, index: 0 }, page), {
    offset: 0,
    index: 1,
  });
  assert.deepEqual(nextReviewCursor({ offset: 0, index: 49 }, page), {
    offset: 50,
    index: 0,
  });
  assert.equal(
    nextReviewCursor(
      { offset: 100, index: 19 },
      { pageSize: 50, itemCount: 20, totalCount: 120 },
    ),
    null,
  );
  assert.deepEqual(previousReviewCursor({ offset: 50, index: 3 }, page), {
    offset: 50,
    index: 2,
  });
  assert.deepEqual(previousReviewCursor({ offset: 50, index: 0 }, page), {
    offset: 0,
    index: 49,
  });
  assert.equal(previousReviewCursor({ offset: 0, index: 0 }, page), null);
});

test("an index stays on a page that shrank", () => {
  assert.equal(clampReviewIndex(4, 10), 4);
  assert.equal(clampReviewIndex(12, 10), 9);
  assert.equal(clampReviewIndex(-1, 10), 0);
  assert.equal(clampReviewIndex(0, 0), -1);
});

test("keys map to review actions", () => {
  assert.deepEqual(reviewKeyAction({ key: "j" }, idle), { type: "NEXT" });
  assert.deepEqual(reviewKeyAction({ key: "K" }, idle), { type: "PREVIOUS" });
  assert.deepEqual(reviewKeyAction({ key: "ArrowDown" }, idle), {
    type: "HIGHLIGHT_NEXT",
  });
  assert.deepEqual(reviewKeyAction({ key: "ArrowUp" }, idle), {
    type: "HIGHLIGHT_PREVIOUS",
  });
  assert.deepEqual(reviewKeyAction({ key: "3" }, idle), {
    type: "HIGHLIGHT",
    index: 2,
  });
  assert.deepEqual(reviewKeyAction({ key: "Enter" }, idle), { type: "ACCEPT" });
  assert.deepEqual(reviewKeyAction({ key: "s" }, idle), {
    type: "FOCUS_SEARCH",
  });
  // "/" opens the global search in the header, so the review never takes it.
  assert.equal(reviewKeyAction({ key: "/" }, idle), null);
  assert.deepEqual(reviewKeyAction({ key: "u" }, idle), {
    type: "MARK_UNKNOWN",
  });
  assert.deepEqual(reviewKeyAction({ key: "Escape" }, idle), { type: "EXIT" });
  assert.equal(reviewKeyAction({ key: "0" }, idle), null);
  assert.equal(reviewKeyAction({ key: "x" }, idle), null);
});

test("keys are left alone when they belong to something else", () => {
  for (const modifier of ["ctrlKey", "metaKey", "altKey"] as const) {
    assert.equal(reviewKeyAction({ key: "j", [modifier]: true }, idle), null);
  }
  const overlay = { ...idle, overlayOpen: true };
  assert.equal(reviewKeyAction({ key: "Enter" }, overlay), null);
  assert.equal(reviewKeyAction({ key: "Escape" }, overlay), null);

  const typing = { ...idle, typing: true };
  assert.equal(reviewKeyAction({ key: "j" }, typing), null);
  assert.equal(reviewKeyAction({ key: "Enter" }, typing), null);
  assert.equal(reviewKeyAction({ key: "1" }, typing), null);
  assert.deepEqual(reviewKeyAction({ key: "Escape" }, typing), {
    type: "BLUR",
  });

  // Enter on a focused button presses that button, nothing more.
  assert.equal(
    reviewKeyAction({ key: "Enter" }, { ...idle, onControl: true }),
    null,
  );
});

test("nothing is decided or left behind while a decision is being saved", () => {
  const busy = { ...idle, busy: true };
  for (const key of ["Enter", "u", "j", "k"]) {
    assert.equal(reviewKeyAction({ key }, busy), null);
  }
  assert.deepEqual(reviewKeyAction({ key: "ArrowDown" }, busy), {
    type: "HIGHLIGHT_NEXT",
  });
  assert.deepEqual(reviewKeyAction({ key: "Escape" }, busy), { type: "EXIT" });
});

test("only the second and later clicks of a multi-click count as repeated", () => {
  assert.equal(isRepeatedClick(1), false);
  assert.equal(isRepeatedClick(2), true);
  assert.equal(isRepeatedClick(3), true);
  // Keyboard activation of a button reports no click count.
  assert.equal(isRepeatedClick(0), false);
  assert.equal(isRepeatedClick(undefined), false);
});
