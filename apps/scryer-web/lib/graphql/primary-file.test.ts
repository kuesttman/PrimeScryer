import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, graphql, parse, validate } from "graphql";
import * as mutations from "./mutations.ts";
import {
  episodeSidePanelDetailQuery,
  mediaSettingsInitQuery,
  previewLibraryPrimaryFilesQuery,
  movieEntityDetailQuery,
  movieSidePanelOverviewQuery,
  movieSidePanelTitleQuery,
  seriesSidePanelOverviewQuery,
  titleMediaFilesQuery,
} from "./queries.ts";
import { userFacingGraphQlErrorMessage } from "./error-message.ts";
import pt from "../i18n/locales/pt_BR.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("only file panels request manual selection", () => {
  for (const query of [
    episodeSidePanelDetailQuery,
    movieEntityDetailQuery,
    movieSidePanelOverviewQuery,
    movieSidePanelTitleQuery,
  ]) {
    assert.deepEqual(validate(schema, parse(query)), []);
    assert.match(query, /\bmanualPrimary\b/);
  }
  assert.match(
    movieEntityDetailQuery,
    /manualPrimary\(seriesMovieLinkId: \$seriesMovieLinkId\)/,
  );
  for (const query of [titleMediaFilesQuery, seriesSidePanelOverviewQuery]) {
    assert.doesNotMatch(query, /\bmanualPrimary\b/);
  }
});

test("set and clear target only the displayed episode, series movie or standalone movie", async () => {
  for (const scope of [
    { episodeId: "second" },
    { seriesMovieLinkId: "L2" },
    {},
  ]) {
    for (const action of ["set", "clear"] as const) {
      const { mutation, variables } = mutations.buildPrimaryFileMutation(
        "title",
        { fileId: "shared", ...scope, action },
      );
      const expected =
        action === "clear"
          ? "clearManualPrimary"
          : "episodeId" in scope
            ? "setPrimaryEpisodeFile"
            : "setPrimaryMovieFile";
      let received;
      const result = await graphql({
        schema,
        source: mutation,
        variableValues: variables,
        rootValue: {
          [expected]: ({ input }: { input: Record<string, string> }) => {
            received = { ...input };
            return { id: input.titleId };
          },
        },
      });
      assert.equal(result.errors, undefined);
      assert.deepEqual(received, {
        titleId: "title",
        fileId: "shared",
        ...scope,
      });
    }
  }
});

test("undo passes the expected current file through both GraphQL inputs", async () => {
  for (const scope of [{}, { episodeId: "episode" }]) {
    const change = {
      fileId: "old",
      expectedPrimaryFileId: "chosen",
      ...scope,
      action: "set" as const,
    };
    const { mutation, variables } = mutations.buildPrimaryFileMutation(
      "title",
      change,
    );
    let received;
    const result = await graphql({
      schema,
      source: mutation,
      variableValues: variables,
      rootValue: {
        ["episodeId" in scope
          ? "setPrimaryEpisodeFile"
          : "setPrimaryMovieFile"]: ({
          input,
        }: {
          input: Record<string, string>;
        }) => {
          received = { ...input };
          return { id: input.titleId };
        },
      },
    });
    assert.equal(result.errors, undefined);
    assert.deepEqual(received, {
      titleId: "title",
      fileId: "old",
      expectedPrimaryFileId: "chosen",
      ...scope,
    });
  }
});

test("a series movie row targets its film even when the file also covers an episode", () => {
  for (const action of ["set", "clear"] as const) {
    const { mutation, variables } = mutations.buildPrimaryFileMutation(
      "title",
      {
        action,
        fileId: "shared",
        episodeId: "episode",
        seriesMovieLinkId: "L2",
      },
    );
    assert.equal(
      mutation,
      action === "set"
        ? mutations.setPrimaryMovieFileMutation
        : mutations.clearManualPrimaryMutation,
    );
    assert.deepEqual(variables.input, {
      titleId: "title",
      fileId: "shared",
      seriesMovieLinkId: "L2",
    });
  }
});

test("primary refusals are translated by reason even if the sentence changes", () => {
  for (const [code, reason] of [
    ["VALIDATION_ERROR", "JOB_PRIMARY_SELECTION_CHANGED"],
    ["TEMPORARY_UNAVAILABLE", "JOB_PRIMARY_SELECTION_UNAVAILABLE"],
    ["VALIDATION_ERROR", "CATALOG_PRIMARY_UNDO_STALE"],
    ["VALIDATION_ERROR", "CATALOG_PRIMARY_UNDO_FILE_MISSING"],
    ["NOT_FOUND", "CATALOG_MEDIA_FILE_NOT_FOUND"],
    ["NOT_FOUND", "CATALOG_SERIES_MOVIE_LINK_NOT_FOUND"],
    ["VALIDATION_ERROR", "CATALOG_PRIMARY_SERIES_MOVIE_LINK_REQUIRED"],
    [
      "VALIDATION_ERROR",
      "CATALOG_SELECTED_FILE_OUTSIDE_TITLE_S_CANONICAL_MOVIE_FOLDER",
    ],
    ["VALIDATION_ERROR", "CATALOG_MOVIE_TITLE_DOES_NOT_CANONICAL_FOLDER_PATH"],
    [
      "VALIDATION_ERROR",
      "CATALOG_PRIMARY_MOVIE_FILE_ONLY_SET_MOVIE_TITLES_SERIES_MOVIE_FILES_EPISODE_FILES",
    ],
  ]) {
    const error = {
      graphQLErrors: [{ extensions: { code, reason }, message: "Reworded" }],
    };
    assert.equal(
      userFacingGraphQlErrorMessage(error, "fallback", (key) => pt[key] ?? key),
      pt["error.reason." + reason],
    );
  }
});

test("library preview advances through an empty sample, passes the page cursor and starts a job for the same library", async () => {
  for (const document of [
    mediaSettingsInitQuery,
    mutations.updateMediaSettingsMutation,
  ]) {
    assert.deepEqual(validate(schema, parse(document)), []);
    assert.match(document, /\bautomaticPrimary\b/);
  }

  const libraryId = "sample";
  assert.equal(
    validate(
      schema,
      parse(`query {
    previewLibraryPrimaryFiles(libraryId: "sample") { total }
  }`),
    ).length,
    1,
  );
  const seen: unknown[] = [];
  for (const after of [null, "cursor"]) {
    const result = await graphql({
      schema,
      source: previewLibraryPrimaryFilesQuery,
      variableValues: { libraryId, after },
      rootValue: {
        previewLibraryPrimaryFiles(args: Record<string, unknown>) {
          seen.push({ ...args });
          return {
            nextCursor: after ? null : "cursor",
            items: !after
              ? []
              : [
                  {
                    titleName: "Example",
                    previousPath: null,
                    selectedPath: "best.mkv",
                  },
                ],
          };
        },
      },
    });
    assert.equal(result.errors, undefined);
    if (!after) {
      assert.deepEqual(
        { ...(result.data?.previewLibraryPrimaryFiles as object) },
        {
          items: [],
          nextCursor: "cursor",
        },
      );
    }
  }
  assert.deepEqual(seen, [
    { libraryId, after: null, limit: 10 },
    { libraryId, after: "cursor", limit: 10 },
  ]);
  const job = await graphql({
    schema,
    source: mutations.selectLibraryPrimaryFilesMutation,
    variableValues: { libraryId },
    rootValue: {
      selectLibraryPrimaryFiles(args: Record<string, unknown>) {
        assert.deepEqual({ ...args }, { libraryId });
        return {
          id: "job",
          jobKey: "LIBRARY_PRIMARY_FILES",
          displayName: "Select primary files",
          category: "LIBRARY",
          section: "PRIMARY",
          status: "QUEUED",
          triggerSource: "MANUAL",
          startedAt: "2027-01-01T12:00:00Z",
        };
      },
    },
  });
  assert.equal(job.errors, undefined);
  assert.ok(job.data?.selectLibraryPrimaryFiles);
});
