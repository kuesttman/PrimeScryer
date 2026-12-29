import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  buildSchema,
  NoUnusedFragmentsRule,
  parse,
  specifiedRules,
  TypeInfo,
  validate,
  visit,
  visitWithTypeInfo,
} from "graphql";
import {
  MEDIA_ANALYSIS_FIELDS,
  MEDIA_DISC_FIELDS,
} from "../types/media-analysis.ts";
import {
  buildReactiveRefreshQuery,
  currentReleaseFilesQuery,
  episodeSidePanelDetailQuery,
  movieEntityDetailQuery,
  movieSidePanelOverviewQuery,
  movieSidePanelTitleQuery,
  seriesSidePanelOverviewQuery,
  TITLE_MEDIA_FILE_FIELDS,
  TITLE_MEDIA_FILE_SOURCE_FIELDS,
  TITLE_MEDIA_FILE_SCORE_FIELDS,
  titleMediaFilesQuery,
} from "./queries.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);
const fragmentRules = specifiedRules.filter(
  (rule) => rule !== NoUnusedFragmentsRule,
);

for (const [type, fields] of [
  ["MediaAnalysisDetailsPayload", MEDIA_ANALYSIS_FIELDS],
  ["MediaDiscMetadataPayload", MEDIA_DISC_FIELDS],
  ["TitleMediaFilePayload", TITLE_MEDIA_FILE_FIELDS],
  [
    "TitleMediaFilePayload",
    TITLE_MEDIA_FILE_FIELDS +
      TITLE_MEDIA_FILE_SCORE_FIELDS +
      TITLE_MEDIA_FILE_SOURCE_FIELDS,
  ],
]) {
  test(`${type} frontend fragment matches the exported API schema`, () => {
    const document = parse(`fragment MediaContract on ${type} { ${fields} }`);
    assert.deepEqual(
      validate(schema, document, fragmentRules).map((error) => error.message),
      [],
    );
  });
}

test("HDR10+ queries retain the frontend property name through an explicit API alias", () => {
  for (const fields of [MEDIA_ANALYSIS_FIELDS, MEDIA_DISC_FIELDS]) {
    assert.match(fields, /hdr10plus:\s*hdr10Plus/);
  }
});

test("only file panels request the fields needed to display file tags", () => {
  const refresh = buildReactiveRefreshQuery([
    {
      key: "titleSidePanelOverview:movie:300:movie",
      kind: "titleSidePanelOverview",
      titleId: "movie",
      blocklistLimit: 300,
      projection: "MOVIE",
    },
  ]);
  for (const [query, showsTags] of [
    [movieSidePanelTitleQuery, true],
    [movieSidePanelOverviewQuery, true],
    [refresh.query, true],
    [episodeSidePanelDetailQuery, true],
    [movieEntityDetailQuery, true],
    [currentReleaseFilesQuery, false],
    [seriesSidePanelOverviewQuery, false],
    [titleMediaFilesQuery, false],
  ] as const) {
    const document = parse(query);
    const typeInfo = new TypeInfo(schema);
    const fileTags: string[][] = [];
    visit(
      document,
      visitWithTypeInfo(typeInfo, {
        Field(field) {
          if (
            field.name.value === "tags" &&
            typeInfo.getParentType()?.name === "TitleMediaFilePayload"
          ) {
            const fields: string[] = [];
            visit(field, {
              Field(node) {
                fields.push(node.name.value);
              },
            });
            fileTags.push(fields);
          }
        },
      }),
    );
    assert.deepEqual(
      fileTags,
      showsTags
        ? [
            [
              "tags",
              "origin",
              "definition",
              "id",
              "code",
              "name",
              "color",
              "symbol",
              "readOnly",
            ],
          ]
        : [],
      query.split("\n")[0],
    );
    if (showsTags) {
      assert.deepEqual(
        validate(schema, document).map((error) => error.message),
        [],
      );
    }
  }
});
