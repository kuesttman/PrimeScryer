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
  for (const query of [titleMediaFilesQuery, seriesSidePanelOverviewQuery]) {
    assert.doesNotMatch(query, /\bmanualPrimary\b/);
  }
});

test("a shared file changes only the displayed episode and movies omit the episode id", async () => {
  for (const episodeId of ["second", undefined]) {
    for (const action of ["set", "clear"] as const) {
      const { mutation, variables } = mutations.buildPrimaryFileMutation(
        "title",
        { fileId: "shared", episodeId, action },
      );
      const expected =
        action === "clear"
          ? "clearManualPrimary"
          : episodeId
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
        ...(episodeId ? { episodeId } : {}),
      });
    }
  }
});

test("primary refusals are translated by reason even if the sentence changes", () => {
  for (const [code, reason] of [
    ["NOT_FOUND", "CATALOG_MEDIA_FILE_NOT_FOUND"],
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
