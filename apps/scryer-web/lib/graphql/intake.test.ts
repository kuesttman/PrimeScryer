import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { buildSchema, Kind, parse, validate } from "graphql";
import * as intake from "./intake.ts";

const schema = buildSchema(
  readFileSync(
    new URL("../../../../api/graphql/schema.graphql", import.meta.url),
    "utf8",
  ),
);

test("the Intake documents cover the archive and undo workflow", () => {
  const names = new Set(
    Object.values(intake).flatMap((source) =>
      parse(source).definitions.flatMap((def) =>
        def.kind === Kind.OPERATION_DEFINITION ? [def.name?.value] : [],
      ),
    ),
  );
  for (const name of [
    "IntakeDiscardPath",
    "SetIntakeDiscardPath",
    "IntakeLibraryDriveBindings",
    "SetIntakeLibraryDriveBinding",
    "ApproveIntakeExecution",
    "IntakeExecution",
    "IntakeExecutionHistory",
    "IntakeExecutionEffects",
    "StartIntakeExecution",
    "PauseIntakeExecution",
    "ResumeIntakeExecution",
    "CancelIntakeExecution",
    "CloseDivergedIntakeExecution",
    "PreviewIntakeUndo",
    "ConfirmIntakeUndo",
  ]) {
    assert.ok(names.has(name), name);
  }
});

test("archive screens request whole-review, whole-run and per-drive totals", () => {
  for (const [document, expected] of [
    [
      intake.intakeExecutionPreviewQuery,
      /selectionTotals\s*\{\s*fileCount\s+folderCount\s+totalBytes/,
    ],
    [
      intake.setIntakeExecutionSelectionMutation,
      /selectionTotals\s*\{\s*fileCount\s+folderCount\s+totalBytes/,
    ],
    [
      intake.intakeExecutionQuery,
      /progress\s*\{\s*counts\s*\{\s*state\s+count\s*\}\s+totalFileCount\s+confirmedFileCount/,
    ],
    [
      intake.intakeExecutionHistoryQuery,
      /progress\s*\{\s*counts\s*\{\s*state\s+count\s*\}\s+totalFileCount\s+confirmedFileCount/,
    ],
    [
      intake.intakeLibraryDriveBindingSummaryQuery,
      /summary\s*\{\s*total\s+ready\s+pending/,
    ],
    [intake.intakeLibraryDriveBindingsQuery, /matchedSampleCount/],
    [
      intake.intakeExecutionQuery,
      /discardPath\s+sourceDriveName\s+sourceFolderName\s+sourceFolderPath/,
    ],
    [
      intake.intakeExecutionHistoryQuery,
      /sourceDriveName\s+sourceFolderName\s+sourceFolderPath/,
    ],
    [intake.currentIntakeBatchQuery, /folderName\s+folderPath/],
    [intake.intakeProfilesQuery, /folderName\s+folderPath/],
    [intake.previewIntakeUndoQuery, /version\s+fileCount/],
  ] as const) {
    assert.match(document, expected);
  }
});

for (const [name, source] of Object.entries(intake)) {
  test(`${name} validates against the Intake schema`, () => {
    assert.deepEqual(
      validate(schema, parse(source)).map((error) => error.message),
      [],
    );
  });
}
