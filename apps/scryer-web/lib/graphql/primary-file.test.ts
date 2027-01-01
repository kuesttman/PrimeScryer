import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { buildSchema, graphql, parse, validate } from "graphql";
import * as mutations from "./mutations.ts";
import {
  episodeSidePanelDetailQuery,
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
